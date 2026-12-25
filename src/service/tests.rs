use super::*;
use crate::queue::{Simulation, Stage};
use axum::body::{Body, to_bytes};
use std::time::Duration;
use tokio::{
    task::{JoinSet, yield_now},
    time::{Instant, advance},
};
use tower::ServiceExt;

const AUTH: &str = "Bearer test-credential";
const EN: &str = r#"{"text":"All twelve tests passed."}"#;
const JA: &str = r#"{"text":"テストが12件すべて成功しました。"}"#;

fn setup(capacity: usize, fail: Option<Stage>) -> (Router, impl Future<Output = ()>) {
    let simulation = Simulation {
        synthesis_ms: 100,
        playback_ms: 200,
        simulate_failure: fail,
    };
    let mut pipeline = Pipeline::Simulated {
        simulation,
        headless: false,
    };
    let (queue, consumer) = Queue::new(capacity, &pipeline).unwrap();
    (router(queue, "test-credential".into()), async move {
        consumer.run(&mut pipeline).await.unwrap()
    })
}

fn post_request(text: &str, key: Option<&str>) -> Request {
    let mut req = Request::post("/v1/speak")
        .header(header::AUTHORIZATION, AUTH)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8");
    if let Some(key) = key {
        req = req.header(IDEMPOTENCY_KEY, key);
    }
    req.body(Body::from(text.to_owned())).unwrap()
}

async fn send(app: &Router, req: Request, status: u16) -> Value {
    let response = app.clone().oneshot(req).await.unwrap();
    let actual = response.status();
    assert!(
        !response
            .headers()
            .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN)
    );
    let body = to_bytes(response.into_body(), MAX_BODY).await.unwrap();
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(actual, status, "{value}");
    value
}

async fn get_json(app: &Router, uri: &str, status: u16) -> Value {
    let req = Request::get(uri)
        .header(header::AUTHORIZATION, AUTH)
        .body(Body::empty())
        .unwrap();
    send(app, req, status).await
}

async fn lookup(app: &Router, receipt: &Value) -> Value {
    get_json(
        app,
        &format!("/v1/jobs/{}", receipt["id"].as_str().unwrap()),
        200,
    )
    .await
}

async fn tick(ms: u64) {
    advance(Duration::from_millis(ms)).await;
    yield_now().await;
}

#[tokio::test(start_paused = true)]
async fn immediate_acknowledgement_and_serial_playback_with_separate_timings() {
    let (app, worker) = setup(2, None);
    tokio::spawn(worker);
    let start = Instant::now();
    let first = send(&app, post_request(EN, None), 202).await;
    let second = send(&app, post_request(JA, None), 202).await;
    assert_eq!(start.elapsed(), Duration::ZERO);
    assert_eq!(first["state"], "queued");
    assert_eq!(second["state"], "queued");
    assert_ne!(first["id"], second["id"]);
    yield_now().await;
    assert_eq!(lookup(&app, &first).await["state"], "synthesizing");
    tick(100).await;
    assert_eq!(lookup(&app, &first).await["state"], "playing");
    tick(199).await;
    assert_eq!(lookup(&app, &second).await["state"], "queued");
    tick(1).await;
    assert_eq!(lookup(&app, &first).await["state"], "played");
    assert_eq!(lookup(&app, &second).await["state"], "synthesizing");
    tick(100).await;
    tick(200).await;
    let done = lookup(&app, &second).await;
    assert_eq!(done["state"], "played");
    assert_eq!(done["queue_wait_ms"], 300.0);
    assert_eq!(done["synthesis_ms"], 100.0);
    assert_eq!(done["playback_ms"], 200.0);
    assert_eq!(done["fallback_played"], false);
    assert!(done["error"].is_null());
    assert!(!done.to_string().contains("テスト"));
}

#[tokio::test(start_paused = true)]
async fn input_errors_share_the_fifo_and_never_echo_input() {
    let (app, worker) = setup(16, None);
    tokio::spawn(worker);
    let ok = send(&app, post_request(EN, None), 202).await;
    let mut alerts = vec![];
    for (body, status, code) in [
        ("{", 400, "malformed_json"),
        ("{}", 422, "invalid_request"),
        (r#"{"text":"　 \n"}"#, 422, "invalid_text"),
        (r#"{"text":"<|secret|>"}"#, 422, "invalid_text"),
        (r#"{"text":"\u0000"}"#, 422, "invalid_text"),
        (r#"{"text":123}"#, 422, "invalid_request"),
        (
            r#"{"text":"secret","voice":"/tmp/example"}"#,
            422,
            "invalid_request",
        ),
        (
            r#"{"text":"secret","url":"https://example.org"}"#,
            422,
            "invalid_request",
        ),
        (r#"["secret"]"#, 422, "invalid_request"),
    ] {
        let receipt = send(&app, post_request(body, None), status).await;
        assert_eq!(receipt["error"], code);
        assert!(!receipt.to_string().contains("secret"));
        alerts.push(receipt);
    }
    yield_now().await;
    tick(100).await;
    assert_eq!(lookup(&app, &alerts[0]).await["state"], "queued");
    tick(200).await;
    assert_eq!(lookup(&app, &ok).await["state"], "played");
    for alert in alerts {
        assert_eq!(lookup(&app, &alert).await["state"], "playing");
        tick(200).await;
        let done = lookup(&app, &alert).await;
        assert_eq!(done["state"], "failed");
        assert_eq!(done["error"], alert["error"]);
        assert_eq!(done["fallback_played"], true);
    }
}

#[tokio::test(start_paused = true)]
async fn concurrent_retries_use_one_slot_even_at_capacity() {
    let (app, worker) = setup(1, None);
    let mut callers = JoinSet::new();
    for _ in 0..32 {
        let app = app.clone();
        callers.spawn(async move { send(&app, post_request(JA, Some("event-1")), 202).await });
    }
    let mut original = None;
    let mut ids = std::collections::HashSet::new();
    while let Some(response) = callers.join_next().await {
        let receipt = response.unwrap();
        ids.insert(receipt["id"].as_str().unwrap().to_owned());
        if receipt["replayed"] == false {
            assert!(original.replace(receipt).is_none());
        }
    }
    assert_eq!(ids.len(), 1);
    let first = original.unwrap();
    send(&app, post_request(EN, Some("event-1")), 409).await;
    send(&app, post_request(EN, Some("event-2")), 429).await;
    let rejected = send(&app, post_request("{", None), 429).await;
    assert!(rejected.get("id").is_none());
    tokio::spawn(worker);
    yield_now().await;
    let second = send(&app, post_request(EN, Some("event-2")), 202).await;
    assert_eq!(second["replayed"], false);
    send(&app, post_request(JA, None), 429).await;
    tick(100).await;
    tick(200).await;
    let replay = send(&app, post_request(&format!(" {JA} "), Some("event-1")), 202).await;
    assert_eq!(replay["id"], first["id"]);
    assert_eq!(replay["state"], "played");
    assert_eq!(lookup(&app, &second).await["state"], "synthesizing");
}

#[tokio::test]
async fn silent_rejections_cannot_fill_the_queue() {
    let (app, _worker) = setup(1, None);
    for uri in [
        "/health",
        "/ready",
        "/v1/jobs/1",
        "/v1/voices",
        "/v1/voices/capabilities",
    ] {
        send(&app, Request::get(uri).body(Body::empty()).unwrap(), 401).await;
    }
    let mut missing = post_request("{", None);
    missing.headers_mut().remove(header::AUTHORIZATION);
    send(&app, missing, 401).await;
    let mut wrong = post_request("{", None);
    wrong
        .headers_mut()
        .insert(header::AUTHORIZATION, "Bearer wrong".parse().unwrap());
    send(&app, wrong, 401).await;
    let mut cross_origin = post_request(EN, None);
    cross_origin
        .headers_mut()
        .insert(header::ORIGIN, "https://example.org".parse().unwrap());
    send(&app, cross_origin, 403).await;
    let mut media = post_request(EN, None);
    media.headers_mut().remove(header::CONTENT_TYPE);
    send(&app, media, 415).await;
    send(&app, post_request(&"x".repeat(MAX_BODY + 1), None), 413).await;
    send(&app, post_request(JA, Some("bad key")), 400).await;
    send(&app, post_request(EN, None), 202).await;
    get_json(&app, "/v1/jobs/absent", 404).await;
}

#[tokio::test]
async fn capability_lookups_validate_names_without_queuing_speech_or_errors() {
    let (app, _worker) = setup(1, None);
    let path = "/v1/voices/capabilities";
    let default = get_json(&app, path, 200).await;
    assert_eq!(default["model"], "simulated");
    assert_eq!(default["voice"], "test");
    assert!(default.get("profile").is_none());
    assert_eq!(
        default["emotion"]["supported"].as_array().unwrap().len(),
        21
    );
    assert_eq!(
        default["speed"],
        json!(["very_slow", "slow", "fast", "very_fast"])
    );
    assert_eq!(default["sfx"].as_array().unwrap().len(), 9);
    assert_eq!(default["pitch"], json!(["low", "high"]));
    assert_eq!(
        default["style"],
        json!(["singing", "shouting", "whispering"])
    );
    let named = get_json(&app, &format!("{path}?voice=kirika"), 200).await;
    assert_eq!(named["voice"], "kirika");
    for (query, status, error) in [
        ("voice=missing", 422, "unknown_voice"),
        ("profile=missing", 422, "unknown_profile"),
        ("voice=test&profile=missing", 422, "unknown_profile"),
        ("voice=..%2Fprivate", 400, "invalid_request"),
        ("profile=", 400, "invalid_request"),
        ("voice=test&voice=kirika", 400, "invalid_request"),
        ("text=private", 400, "invalid_request"),
    ] {
        let reply = get_json(&app, &format!("{path}?{query}"), status).await;
        assert_eq!(reply["error"], error);
        assert!(reply.get("id").is_none());
        assert!(!reply.to_string().contains("private"));
    }
    send(&app, post_request(EN, None), 202).await;
}

#[tokio::test]
async fn discovery_is_read_only_and_retries_cover_all_speech_settings() {
    let (app, _worker) = setup(1, None);
    assert_eq!(
        get_json(&app, "/v1/voices", 200).await,
        json!({"default_voice":"test", "voices":["kirika","test"]})
    );
    let body = r#"{"voice":"kirika","text":"Done!","emotion":"elation","sfx":"laughter","style":"singing","speed":"fast","pitch":"high"}"#;
    let key = Some("build-1");
    let first = send(&app, post_request(body, key), 202).await;
    let mut parsed: Value = serde_json::from_str(body).unwrap();
    let reordered = serde_json::to_string_pretty(&parsed).unwrap();
    let retry = send(&app, post_request(&reordered, key), 202).await;
    assert_eq!(retry["replayed"], true);
    assert_eq!(retry["id"], first["id"]);
    for field in ["voice", "emotion", "sfx", "style", "speed", "pitch"] {
        let old = parsed[field].take();
        let conflict = send(&app, post_request(&parsed.to_string(), key), 409).await;
        assert_eq!(conflict["error"], "idempotency_conflict");
        parsed[field] = old;
    }
}

#[tokio::test]
async fn user_input_cannot_supply_arbitrary_worker_options_or_tags() {
    let (app, _worker) = setup(16, None);
    for (field, value) in [
        ("voice", json!("../private")),
        ("voice_ref", json!("file.wav")),
        ("emotion", json!("elation|><|style:singing")),
        ("emotion", json!({"elation":null})),
        ("sfx", json!("chime")),
        ("style", json!("invalid")),
        ("pitch", json!(1.2)),
        ("speed", json!("speed_fast")),
    ] {
        let body = json!({"text":"private", (field):value});
        let receipt = send(&app, post_request(&body.to_string(), None), 422).await;
        assert_eq!(receipt["error"], "invalid_request");
        assert!(!receipt.to_string().contains("private"));
    }
    let unknown = send(
        &app,
        post_request(r#"{"voice":"absent","text":"private"}"#, None),
        422,
    )
    .await;
    assert_eq!(unknown["error"], "unknown_voice");
    assert!(!unknown.to_string().contains("absent"));
    let raw = send(
        &app,
        post_request(
            r#"{"voice":"test","emotion":"relief","text":"<|sfx:sigh|>Ahh"}"#,
            None,
        ),
        422,
    )
    .await;
    assert_eq!(raw["error"], "invalid_text");
}

#[tokio::test(start_paused = true)]
async fn independent_concurrent_callers_drain_in_admission_order() {
    let (app, worker) = setup(16, None);
    tokio::spawn(worker);
    let mut callers = JoinSet::new();
    for index in 0..16 {
        let app = app.clone();
        callers.spawn(async move {
            let key = format!("build-{index}");
            send(&app, post_request(EN, Some(&key)), 202).await
        });
    }
    let mut receipts = Vec::new();
    while let Some(result) = callers.join_next().await {
        receipts.push(result.unwrap());
    }
    receipts.sort_by_key(|receipt| {
        let id = receipt["id"].as_str().unwrap();
        id.split_once('-').unwrap().1.parse::<usize>().unwrap()
    });
    for (i, receipt) in receipts.iter().enumerate() {
        let active = lookup(&app, receipt).await;
        assert_eq!(active["state"], "synthesizing");
        assert_eq!(active["queue_wait_ms"], (300 * i) as f64);
        tick(100).await;
        assert_eq!(lookup(&app, receipt).await["state"], "playing");
        for later in &receipts[i + 1..] {
            assert_eq!(lookup(&app, later).await["state"], "queued");
        }
        tick(200).await;
        assert_eq!(lookup(&app, receipt).await["state"], "played");
    }
}

#[tokio::test(start_paused = true)]
async fn invalid_retries_share_one_alert_and_history_is_bounded() {
    let (app, worker) = setup(1, None);
    tokio::spawn(worker);
    let first = send(&app, post_request("{", Some("bad")), 400).await;
    let retry = send(&app, post_request("{", Some("bad")), 400).await;
    assert_eq!(first["id"], retry["id"]);
    assert_eq!(retry["replayed"], true);
    yield_now().await;
    tick(200).await;
    for _ in 0..256 {
        send(&app, post_request(EN, None), 202).await;
        yield_now().await;
        tick(100).await;
        tick(200).await;
    }
    get_json(
        &app,
        &format!("/v1/jobs/{}", first["id"].as_str().unwrap()),
        404,
    )
    .await;
    let fresh = send(&app, post_request(EN, Some("bad")), 202).await;
    assert_eq!(fresh["replayed"], false);
}

#[tokio::test]
async fn health_is_independent_from_worker_availability() {
    let (app, worker) = setup(2, None);
    let ready = get_json(&app, "/ready", 200).await;
    assert_eq!(ready["mode"], "simulated");
    assert_eq!(ready["ready"], true);
    drop(worker);
    get_json(&app, "/health", 200).await;
    assert_eq!(get_json(&app, "/ready", 503).await["ready"], false);
    send(&app, post_request(EN, None), 503).await;
}

#[tokio::test(start_paused = true)]
async fn post_admission_failures_only_claim_a_fallback_if_it_played() {
    for (stage, code, played) in [
        (Stage::Synthesis, "synthesis_failed", true),
        (Stage::Playback, "playback_failed", false),
    ] {
        let (app, worker) = setup(1, Some(stage));
        tokio::spawn(worker);
        let receipt = send(&app, post_request(EN, None), 202).await;
        yield_now().await;
        tick(100).await;
        tick(200).await;
        let done = lookup(&app, &receipt).await;
        assert_eq!(done["state"], "failed");
        assert_eq!(done["error"], code);
        assert_eq!(done["fallback_played"], played);
    }
}

fn stream_request(key: &str, confirm: bool) -> Request {
    let mut request = post_request(EN, Some(key));
    *request.uri_mut() = "/v1/speak/stream".parse().unwrap();
    if confirm {
        request
            .headers_mut()
            .insert(ACK_HEADER, "1".parse().unwrap());
    }
    request
}

fn acknowledgement(id: &str, played: bool) -> Request {
    Request::post(format!("/v1/jobs/{id}/playback"))
        .header(header::AUTHORIZATION, AUTH)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"played":played}).to_string()))
        .unwrap()
}

#[tokio::test(start_paused = true)]
async fn streamed_pcm_waits_for_client_drain_and_never_replays_audio() {
    let (app, worker) = setup(2, None);
    tokio::spawn(worker);
    let response = app
        .clone()
        .oneshot(stream_request("once", true))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()[header::CONTENT_TYPE], PCM_TYPE);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let id = response.headers()[JOB_HEADER].to_str().unwrap().to_owned();
    let receipt = json!({"id":id});
    let next = send(&app, post_request(JA, None), 202).await;
    send(&app, acknowledgement(&id, true), 409).await;
    let pcm = to_bytes(response.into_body(), MAX_BODY).await.unwrap();
    assert_eq!(pcm.as_ref(), &[0; 200 * 48]);
    assert_eq!(lookup(&app, &receipt).await["state"], "playing");
    tick(1000).await;
    assert_eq!(lookup(&app, &next).await["state"], "queued");
    let replay = send(&app, stream_request("once", true), 202).await;
    assert_eq!(replay["id"], id);
    assert_eq!(replay["replayed"], true);
    send(&app, post_request(EN, Some("once")), 409).await;
    let mut both = stream_request("once", true);
    both.headers_mut()
        .insert(PLAYBACK_HEADER, "both".parse().unwrap());
    send(&app, both, 409).await;
    send(
        &app,
        acknowledgement(next["id"].as_str().unwrap(), true),
        409,
    )
    .await;
    let mut unauth = acknowledgement(&id, true);
    unauth.headers_mut().remove(header::AUTHORIZATION);
    send(&app, unauth, 401).await;
    let done = send(&app, acknowledgement(&id, true), 200).await;
    assert_eq!(done["id"], id);
    assert_eq!(done["playback"], "client");
    assert_eq!(done["state"], "played");
    assert_eq!(done["playback_ms"], 1200.);
    send(&app, acknowledgement(&id, false), 409).await;
    assert_eq!(lookup(&app, &next).await["state"], "synthesizing");
}

#[tokio::test(start_paused = true)]
async fn disconnected_or_unconfirmed_clients_release_the_queue() {
    let (app, worker) = setup(2, None);
    tokio::spawn(worker);
    for scenario in ["disconnect", "missing", "negative"] {
        let response = app
            .clone()
            .oneshot(stream_request(scenario, true))
            .await
            .unwrap();
        let id = response.headers()[JOB_HEADER].to_str().unwrap().to_owned();
        if scenario == "disconnect" {
            drop(response);
            yield_now().await;
        } else {
            to_bytes(response.into_body(), MAX_BODY).await.unwrap();
            if scenario == "negative" {
                send(&app, acknowledgement(&id, false), 200).await;
            } else {
                tick(71_000).await;
                send(&app, acknowledgement(&id, true), 409).await;
            }
        }
        let job = lookup(&app, &json!({"id":id})).await;
        assert_eq!(job["state"], "failed", "{scenario}");
        assert_eq!(job["error"], "playback_failed");
        assert_eq!(job["fallback_played"], false);
        let replay = send(&app, stream_request(scenario, true), 202).await;
        assert_eq!(replay["replayed"], true);
        assert_eq!(replay["error"], "playback_failed");
        assert_eq!(get_json(&app, "/ready", 200).await["ready"], true);
    }
    send(&app, post_request(JA, None), 202).await;
}

#[tokio::test(start_paused = true)]
async fn raw_stream_is_authenticated_bounded_and_does_not_claim_local_playback() {
    let (app, worker) = setup(1, None);
    let mut unauth = stream_request("stream", false);
    unauth.headers_mut().remove(header::AUTHORIZATION);
    send(&app, unauth, 401).await;
    for (name, value) in [(PLAYBACK_HEADER, "nowhere"), (ACK_HEADER, "invalid")] {
        let mut bad = stream_request("stream", false);
        bad.headers_mut().insert(name, value.parse().unwrap());
        send(&app, bad, 400).await;
    }
    let mut duplicate = stream_request("stream", true);
    duplicate
        .headers_mut()
        .append(ACK_HEADER, "1".parse().unwrap());
    send(&app, duplicate, 400).await;
    let response = app
        .clone()
        .oneshot(stream_request("stream", false))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    send(&app, post_request(JA, None), 429).await;
    let id = response.headers()[JOB_HEADER].to_str().unwrap().to_owned();
    tokio::spawn(worker);
    to_bytes(response.into_body(), MAX_BODY).await.unwrap();
    let job = lookup(&app, &json!({"id":id})).await;
    assert_eq!(job["state"], "streamed");
    send(&app, acknowledgement(&id, true), 409).await;
}

fn control(path: &str, value: Value) -> Request {
    Request::post(path)
        .header(header::AUTHORIZATION, AUTH)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(value.to_string()))
        .unwrap()
}

#[tokio::test(start_paused = true)]
async fn scheduling_cancellation_and_replays_preserve_queue_slots() {
    let (app, worker) = setup(3, None);
    tokio::spawn(worker);
    let active = send(&app, post_request(EN, None), 202).await;
    yield_now().await;
    let normal = send(&app, post_request(JA, None), 202).await;
    let old_body = r#"{"text":"old","group":"build"}"#;
    let old = send(&app, post_request(old_body, Some("old-id")), 202).await;
    let urgent = send(
        &app,
        post_request(r#"{"text":"urgent","priority":"urgent"}"#, None),
        202,
    )
    .await;
    let new = send(
        &app,
        post_request(r#"{"text":"new","group":"build"}"#, None),
        202,
    )
    .await;
    assert_eq!(lookup(&app, &old).await["diagnostic"], "superseded");
    let replay = send(&app, post_request(old_body, Some("old-id")), 202).await;
    assert_eq!(replay["state"], "cancelled");
    assert_eq!(replay["error"], "cancelled");
    let view = get_json(&app, "/v1/queue", 200).await;
    assert_eq!(view["depth"], 3);
    assert_eq!(view["active"]["id"], active["id"]);
    for (index, expected) in [urgent.clone(), normal, new].iter().enumerate() {
        assert_eq!(view["pending"][index]["id"], expected["id"]);
        assert_eq!(view["pending"][index]["position"], index + 1);
    }
    let path = format!("/v1/jobs/{}/cancel", active["id"].as_str().unwrap());
    send(&app, Request::post(&path).body(Body::empty()).unwrap(), 401).await;
    assert_eq!(
        send(&app, control(&path, json!({})), 200).await["state"],
        "cancelled"
    );
    yield_now().await;
    assert_eq!(lookup(&app, &urgent).await["state"], "synthesizing");
    tick(100).await;
    tick(200).await;
    assert_eq!(lookup(&app, &urgent).await["state"], "played");
    let snapshot = get_json(&app, "/v1/queue", 200).await;
    assert_eq!(snapshot["pending"][0]["estimated_wait_ms"], 300);
    assert_eq!(
        send(&app, control("/v1/stop", json!({})), 200).await["cancelled"],
        2
    );
    assert_eq!(get_json(&app, "/v1/queue", 200).await["depth"], 0);
}

#[tokio::test(start_paused = true)]
async fn expiry_releases_stream_even_while_another_job_waits_for_confirmation() {
    let (app, worker) = setup(1, None);
    tokio::spawn(worker);
    let response = app
        .clone()
        .oneshot(stream_request("active", true))
        .await
        .unwrap();
    let id = response.headers()[JOB_HEADER].to_str().unwrap().to_owned();
    to_bytes(response.into_body(), MAX_BODY).await.unwrap();
    let expiring = control("/v1/speak/stream", json!({"text":"old","expires_in":1}));
    let response = app.clone().oneshot(expiring).await.unwrap();
    let expires = response.headers()[JOB_HEADER].to_str().unwrap().to_owned();
    tick(1200).await;
    assert!(
        to_bytes(response.into_body(), MAX_BODY)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        get_json(&app, &format!("/v1/jobs/{expires}"), 200).await["state"],
        "expired"
    );
    send(&app, post_request(EN, None), 202).await;
    send(
        &app,
        control(&format!("/v1/jobs/{id}/playback"), json!([true])),
        400,
    )
    .await;
    assert_eq!(
        send(&app, acknowledgement(&id, true), 200).await["state"],
        "played"
    );
}

#[tokio::test(start_paused = true)]
async fn mute_interrupts_active_audio_and_blocks_even_urgent_until_timeout() {
    let (app, worker) = setup(3, None);
    tokio::spawn(worker);
    let a = send(&app, post_request(EN, None), 202).await;
    yield_now().await;
    let b = send(&app, post_request(JA, None), 202).await;
    send(&app, control("/v1/mute", json!({"seconds":0})), 400).await;
    send(&app, control("/v1/mute", json!({"seconds":1})), 200).await;
    for job in [a, b] {
        assert_eq!(lookup(&app, &job).await["diagnostic"], "muted");
    }
    let body = r#"{"text":"important","priority":"urgent"}"#;
    send(&app, post_request(body, None), 423).await;
    tick(1001).await;
    send(&app, post_request(body, None), 202).await;
    let invalid = send(&app, post_request(r#"{"bad":"#, None), 400).await;
    assert_eq!(invalid["error"], "malformed_json");
    send(&app, post_request(r#"{"text":"a","text":"b"}"#, None), 422).await;
}

#[test]
fn only_on_demand_servers_default_to_fifteen_minutes_idle() {
    use clap::Parser;
    for (args, expected) in [
        (vec![], None),
        (vec!["--on-demand"], Some(900)),
        (vec!["--on-demand", "--idle-unload", "3m"], Some(180)),
        (vec!["--idle-unload", "1h"], Some(3600)),
    ] {
        let cli = crate::Cli::try_parse_from(["kirika", "serve"].into_iter().chain(args)).unwrap();
        let crate::Action::Serve(options) = cli.command else {
            unreachable!()
        };
        assert_eq!(options.live.idle_unload, expected);
    }
}
