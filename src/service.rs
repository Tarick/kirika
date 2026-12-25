//! Authenticated HTTP API for the resident speech worker and simulator.
use crate::{
    Config,
    cli::server::{Listener, Live as LiveArgs, Serve, ServeMode},
    delivery::Delivery,
    live::Live,
    protocol::{
        ACK_HEADER, IDEMPOTENCY_KEY, JOB_HEADER, PCM_TYPE, PLAYBACK_HEADER, Playback,
        valid_event_id,
    },
    queue::{Failure, Pipeline, Queue, Rejected},
    speech::{Speech, VoiceSelection},
    token, validate_text,
};
use anyhow::{Context, Result};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{
        DefaultBodyLimit, Path, Query, Request, State,
        rejection::{BytesRejection, QueryRejection},
    },
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path as FsPath;
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;

const MAX_BODY: usize = 16 * 1024;

pub async fn serve(dir: &FsPath, opts: Serve) -> Result<()> {
    enum Source {
        Live(Box<Config>, Option<std::path::PathBuf>),
        Simulated(crate::queue::Simulation),
    }
    let Serve { mode, live } = opts;
    let (listener, source, on_demand, idle_unload) = match mode {
        Some(ServeMode::Simulate {
            listener,
            simulation,
        }) => (listener, Source::Simulated(simulation), false, None),
        None => {
            let LiveArgs {
                listener,
                inference,
                isolated_dir,
                on_demand,
                idle_unload,
            } = live;
            let cfg = Config::load(&dir.join("config.toml"), &inference)?;
            (
                listener,
                Source::Live(Box::new(cfg), isolated_dir),
                on_demand,
                idle_unload,
            )
        }
    };
    let Listener {
        port,
        bind,
        headless,
        queue_capacity,
    } = listener;
    let port = port.unwrap_or(crate::protocol::DEFAULT_PORT);
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate())?;
    let secret = token::load_or_create(dir)?;
    let listener = TcpListener::bind((bind, port))
        .await
        .with_context(|| format!("bind Kirika on {}:{port}", bind))?;
    if !bind.is_loopback() {
        eprintln!(
            "Warning: Kirika is listening beyond loopback. HTTP sends the bearer token and text unencrypted. Restrict access to trusted clients and use an encrypted connection."
        );
    }
    let mut pipeline = match source {
        Source::Live(cfg, isolated_dir) => {
            Pipeline::Live(Box::new(Live::new(*cfg, isolated_dir, headless).await?))
        }
        Source::Simulated(simulation) => Pipeline::Simulated {
            simulation,
            headless,
        },
    };
    let (queue, mut consumer) =
        Queue::configured(queue_capacity.into(), &pipeline, Delivery::load(dir)?)?;
    consumer.idle_unload = idle_unload.map(std::time::Duration::from_secs);
    let control = on_demand.then(|| crate::demand::listen(dir)).transpose()?;
    let mut shutdown_peer = None;
    let mode = queue.mode();
    let app = router(queue, secret);
    eprintln!(
        "Kirika listening on http://{} ({mode})",
        listener.local_addr()?
    );
    let result = tokio::select! {
        result = axum::serve(listener, app) => result.context("serve HTTP"),
        result = consumer.run(&mut pipeline) => result,
        result = crate::demand::log::maintain(), if on_demand => result.context("rotate service log"),
        peer = crate::demand::wait_for_shutdown(control) => {
            shutdown_peer = Some(peer?);
            Ok(())
        }
        _ = tokio::signal::ctrl_c() => Ok(()),
        _ = term.recv() => Ok(()),
    };
    if let Pipeline::Live(live) = &mut pipeline {
        live.shutdown().await;
    }
    eprintln!("Stopped Kirika. Pending notifications discarded.");
    drop(shutdown_peer);
    result
}

fn router(queue: Queue, secret: String) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
        .route("/v1/voices", get(voices))
        .route("/v1/voices/capabilities", get(voice_capabilities))
        .route("/v1/queue", get(snapshot))
        .route("/v1/jobs/{id}/cancel", post(cancel))
        .route("/v1/stop", post(stop))
        .route("/v1/mute", post(mute))
        .route("/v1/unmute", post(unmute))
        .route("/v1/warmup", post(warmup))
        .route("/v1/speak", post(speak))
        .route("/v1/speak/stream", post(stream))
        .route("/v1/jobs/{id}", get(job))
        .route("/v1/jobs/{id}/playback", post(confirm))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .layer(middleware::from_fn_with_state(secret, authorize))
        .with_state(queue)
}

fn error(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({"error":code}))).into_response()
}

async fn authorize(State(secret): State<String>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    let mut auth = headers.get_all(header::AUTHORIZATION).iter();
    let matches = auth
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split_once(' '))
        .is_some_and(|(scheme, value)| {
            scheme.eq_ignore_ascii_case("bearer")
                && bool::from(value.as_bytes().ct_eq(secret.as_bytes()))
        });
    if !matches || auth.next().is_some() {
        let mut response = error(StatusCode::UNAUTHORIZED, "unauthorized");
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, "Bearer".parse().unwrap());
        return response;
    }
    if headers.contains_key(header::ORIGIN) {
        return error(StatusCode::FORBIDDEN, "origin_not_allowed");
    }
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
}

async fn health(State(queue): State<Queue>) -> Json<Value> {
    Json(json!({"status":"ok","mode":queue.mode()}))
}

async fn ready(State(queue): State<Queue>) -> impl IntoResponse {
    let (ready, response) = queue.readiness();
    let status = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status, Json(response))
}

async fn job(State(queue): State<Queue>, Path(id): Path<String>) -> Response {
    match queue.lookup(&id) {
        Some(job) => {
            let mut response = json!(job);
            response["mode"] = json!(queue.mode());
            Json(response).into_response()
        }
        None => error(StatusCode::NOT_FOUND, "unknown_job"),
    }
}

async fn snapshot(State(queue): State<Queue>) -> Json<Value> {
    Json(queue.snapshot())
}

async fn cancel(State(queue): State<Queue>, Path(id): Path<String>) -> Response {
    match queue.cancel(&id) {
        Some(job) if job.state == crate::queue::Phase::Cancelled => {
            Json(json!(job)).into_response()
        }
        Some(_) => error(StatusCode::CONFLICT, "already_finished"),
        None => error(StatusCode::NOT_FOUND, "unknown_job"),
    }
}

async fn stop(State(queue): State<Queue>) -> Json<Value> {
    Json(json!({"cancelled":queue.stop()}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mute {
    seconds: Option<u64>,
}

async fn mute(State(queue): State<Queue>, Json(value): Json<Value>) -> Response {
    let Ok(Mute { seconds }) = serde_json::from_value(value.clone()) else {
        return error(StatusCode::BAD_REQUEST, "invalid_mute");
    };
    if !value.is_object() || seconds.is_some_and(|v| !(1..=31_536_000).contains(&v)) {
        return error(StatusCode::BAD_REQUEST, "invalid_mute");
    }
    queue.mute(true, seconds);
    Json(queue.snapshot()).into_response()
}

async fn unmute(State(queue): State<Queue>) -> Json<Value> {
    queue.mute(false, None);
    Json(queue.snapshot())
}

async fn warmup(State(queue): State<Queue>) -> impl IntoResponse {
    queue.warmup();
    (
        StatusCode::ACCEPTED,
        Json(json!({"model":queue.status().model})),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Confirmation {
    played: bool,
    diagnostic: Option<String>,
}

async fn confirm(
    State(queue): State<Queue>,
    Path(id): Path<String>,
    Json(value): Json<Value>,
) -> Response {
    if !value.is_object() {
        return error(StatusCode::BAD_REQUEST, "invalid_confirmation");
    }
    let Ok(ack) = serde_json::from_value::<Confirmation>(value) else {
        return error(StatusCode::BAD_REQUEST, "invalid_confirmation");
    };
    let diagnostic = match ack.diagnostic.as_deref() {
        None => None,
        Some("client_playback_failed") if !ack.played => Some("client_playback_failed"),
        Some("stream_interrupted") if !ack.played => Some("stream_interrupted"),
        _ => return error(StatusCode::BAD_REQUEST, "invalid_confirmation"),
    };
    let Some(job) = queue.confirm(&id, ack.played, diagnostic).await else {
        return error(StatusCode::CONFLICT, "unexpected_confirmation");
    };
    let mut response = json!(job);
    response["mode"] = json!(queue.mode());
    if let Some(problem) = job.error {
        response["message"] = json!(problem.detail());
    }
    Json(response).into_response()
}

async fn voices(State(queue): State<Queue>) -> Json<Value> {
    Json(queue.catalog.voice_catalog())
}

async fn voice_capabilities(
    State(queue): State<Queue>,
    query: Result<Query<VoiceSelection>, QueryRejection>,
) -> Response {
    let Ok(Query(VoiceSelection { voice, profile })) = query else {
        return error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let mut defaults = Speech {
        voice,
        profile,
        ..Default::default()
    };
    if queue.delivery.apply_profile(&mut defaults).is_err() {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "unknown_profile");
    }
    match queue.catalog.voice_capabilities(&defaults) {
        Ok(capabilities) => Json(capabilities).into_response(),
        Err(reason) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error":reason, "message":reason.detail()})),
        )
            .into_response(),
    }
}

fn parse(body: &[u8], voices: &[String]) -> Result<Speech, Failure> {
    // Check all syntax before schema validation, without discarding duplicate fields.
    serde_json::from_slice::<serde::de::IgnoredAny>(body).map_err(|_| Failure::MalformedJson)?;
    let message = serde_json::from_slice::<Speech>(body).map_err(|_| Failure::InvalidRequest)?;
    // Serde also accepts positional arrays for structs. The API accepts only objects.
    if !body.trim_ascii_start().starts_with(b"{") {
        return Err(Failure::InvalidRequest);
    }
    validate_text(&message.text).map_err(|_| Failure::InvalidText)?;
    if let Some(name) = &message.voice
        && !voices.contains(name)
    {
        return Err(Failure::UnknownVoice);
    }
    Ok(message)
}

async fn speak(
    State(queue): State<Queue>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    submit(queue, headers, body, Playback::Server, false)
}

async fn stream(
    State(queue): State<Queue>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let mut destinations = headers.get_all(PLAYBACK_HEADER).iter();
    let playback = match (
        destinations.next().map(|v| v.as_bytes()),
        destinations.next(),
    ) {
        (None | Some(b"client"), None) => Playback::Client,
        (Some(b"both"), None) => Playback::Both,
        (Some(b"file"), None) => Playback::File,
        _ => return error(StatusCode::BAD_REQUEST, "invalid_playback"),
    };
    let mut confirmations = headers.get_all(ACK_HEADER).iter();
    let confirm = match (confirmations.next(), confirmations.next()) {
        (None, None) => false,
        (Some(v), None) if v == "1" => true,
        _ => return error(StatusCode::BAD_REQUEST, "invalid_ack"),
    };
    if playback == Playback::File && confirm {
        return error(StatusCode::BAD_REQUEST, "invalid_ack");
    }
    submit(queue, headers, body, playback, confirm)
}

fn submit(
    queue: Queue,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
    playback: Playback,
    confirm: bool,
) -> Response {
    let body = match body {
        Ok(bytes) => bytes,
        Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return error(StatusCode::PAYLOAD_TOO_LARGE, "body_too_large");
        }
        Err(_) => return error(StatusCode::BAD_REQUEST, "body_read_failed"),
    };
    let json_content = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"));
    if !json_content {
        return error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "expected_json");
    }
    let input = parse(&body, &queue.catalog.list.voices);
    let problem = input.as_ref().err().copied();
    let mut keys = headers.get_all(IDEMPOTENCY_KEY).iter();
    let retry = if let Some(key) = keys.next() {
        let Ok(key) = key.to_str() else {
            return error(StatusCode::BAD_REQUEST, "invalid_idempotency_key");
        };
        if keys.next().is_some() || !valid_event_id(key) {
            return error(StatusCode::BAD_REQUEST, "invalid_idempotency_key");
        }
        // Serialize the typed request in field order. JSON formatting doesn't
        // affect retries, but a change to any speech option does.
        let mut digest = Sha256::new();
        digest.update([u8::from(problem.is_some())]);
        match &input {
            Ok(speech) => digest.update(serde_json::to_vec(speech).expect("serializable speech")),
            Err(_) => digest.update(&body),
        }
        Some((key.to_owned(), digest.finalize().into()))
    } else {
        None
    };
    // Fingerprint the original options so a profile and explicit overrides remain distinct.
    let input = input.and_then(|mut speech| {
        queue
            .delivery
            .apply(&mut speech)
            .map_err(|_| Failure::InvalidRequest)?;
        queue.catalog.resolve(speech)
    });
    let problem = input.as_ref().err().copied();
    let receipt = match queue.submit(input, retry, playback, confirm) {
        Ok(receipt) => receipt,
        Err(Rejected::Muted) => return error(StatusCode::LOCKED, "muted"),
        Err(Rejected::QuietHours) => return error(StatusCode::LOCKED, "quiet_hours"),
        Err(Rejected::Full) => return error(StatusCode::TOO_MANY_REQUESTS, "queue_full"),
        Err(Rejected::Conflict) => return error(StatusCode::CONFLICT, "idempotency_conflict"),
        Err(Rejected::Unavailable)
            if matches!(playback, Playback::Server | Playback::Both)
                && queue.status().audio == "disabled" =>
        {
            return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({
                "error":"unavailable", "message":"This server is headless. Use --playback client."
            }))).into_response();
        }
        Err(Rejected::Unavailable) => return error(StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
    };
    let job = receipt.job;
    let mut reply = json!({
        "id":job.id, "state":job.state, "mode":queue.mode(), "replayed":receipt.replayed, "position":job.position,"estimated_wait_ms":job.estimated_wait_ms
    });
    let status = match problem {
        Some(problem) => {
            reply["error"] = json!(problem);
            reply["message"] = json!(problem.detail());
            if problem == Failure::MalformedJson {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::UNPROCESSABLE_ENTITY
            }
        }
        None => StatusCode::ACCEPTED,
    };
    if let Some(audio) = receipt.audio {
        // Admitted validation failures stream their cached announcement with the
        // original 400/422 status. Rejections and replays are always JSON.
        let status = if problem.is_none() {
            StatusCode::OK
        } else {
            status
        };
        return (
            status,
            [
                (header::CONTENT_TYPE.as_str(), PCM_TYPE),
                (JOB_HEADER, &job.id),
            ],
            audio,
        )
            .into_response();
    }
    if let Some(error) = job.error {
        reply["diagnostic"] = json!(job.diagnostic);
        reply["error"] = json!(error);
        reply["message"] = json!(error.detail());
    }
    (status, Json(reply)).into_response()
}

#[cfg(test)]
mod tests;
