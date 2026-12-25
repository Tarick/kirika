//! Test-only audio.cpp stand-in. Reuse the integration test executable so the
//! service still starts, kills and replaces a real child process. No helper
//! binary or mock entry point ships in Kirika.
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{env, fs, io::Write, path::Path, time::Duration};
use tokio::{net::UnixListener, time::sleep};

// Answer the two CLI probes without test harness output on stdout. exec keeps
// the same PID and parent-death signal for the long-lived worker.
pub const LAUNCHER: &str = r#"#!/bin/sh
set -eu
case "$1" in
    --version) printf 'mock audio.cpp\nbackends:cpu,vulkan\n' ;;
    --backend)
        if [ "$2" = cpu ]; then
            echo '{"devices":[{"backend":"cpu","type":"cpu","index":0,"name":"CPU","description":"Mock CPU"}]}'
            exit 0
        fi
        [ "$2" = vulkan ] && [ "$3" = --list-devices ] && [ "$4" = --json ] || exit 2
        echo '{"devices":[{"backend":"vulkan","type":"gpu","index":0,"name":"Mock GPU","description":"Mock GPU"}]}'
        ;;
    --no-ui)
        [ "$2" = --config ]
        export MOCK_WORKER_CONFIG="$3"
        exec "$MOCK_WORKER_EXE" --exact worker::serve --ignored --nocapture
        ;;
    *) exit 2 ;;
esac
"#;

async fn speech(Json(request): Json<Value>) -> Response {
    let mut log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(env::var_os("MOCK_WORKER_LOG").unwrap())
        .unwrap();
    writeln!(log, "{request}").unwrap();
    let input = request["input"].as_str().unwrap();
    if input.starts_with("<|emotion:fear|>")
        && let Ok(mode) = env::var("MOCK_FEAR_ERROR")
    {
        match mode.as_str() {
            "limit" => return (StatusCode::BAD_REQUEST, "token limit reached").into_response(),
            "reject" => return (StatusCode::BAD_REQUEST, "invalid input").into_response(),
            "limit_42" if request["options"]["seed"] == 42 => {
                let delta = json!({"type":"speech.audio.delta","audio":STANDARD.encode([0, 4])});
                let error = json!({"type":"speech.audio.error","message":"max_tokens reached"});
                return (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    format!("data: {delta}\n\ndata: {error}\n\n"),
                )
                    .into_response();
            }
            _ => {}
        }
    }
    if request["model"] == "kokoro"
        && (request["voice"].as_str().is_none()
            || request.get("options").is_some()
            || input.contains("<|")
            || env::var_os("MOCK_NO_KOKORO").is_some()
            || (request["voice"] == "jm_kumo" && env::var_os("MOCK_NO_JAPANESE").is_some()))
    {
        return (StatusCode::BAD_REQUEST, "bad Kokoro request").into_response();
    }
    if input.contains("FAIL_ONCE") {
        let marker = env::var_os("MOCK_FAIL_MARKER").unwrap();
        if !Path::new(&marker).exists() {
            fs::write(marker, []).unwrap();
            sleep(Duration::from_millis(800)).await;
            return (StatusCode::INTERNAL_SERVER_ERROR, "mock synthesis failure").into_response();
        }
    }
    if input.contains("BUSY_TRAFFIC") {
        sleep(Duration::from_millis(450)).await;
    }
    if input.contains("CANCEL_DURING_EXPORT") {
        sleep(Duration::from_secs(5)).await;
    }

    // 200 ms of non-silent mono PCM16, long enough to exercise prebuffering.
    let frames = if input.starts_with("Good morning.")
        || request["options"]["instruct"].is_string()
        || (input.starts_with("<|emotion:")
            && env::var_os("MOCK_REFERENCE").is_some()
            && (env::var_os("MOCK_SHORT_ANGER").is_none()
                || !input.starts_with("<|emotion:anger|>")))
    {
        24_000
    } else {
        4800
    };
    let pcm: Vec<u8> = (0..frames)
        .flat_map(|i| {
            let phase = std::f32::consts::TAU * 440. * i as f32 / 24_000.;
            ((4500. * phase.sin()) as i16).to_le_bytes()
        })
        .collect();
    let delta = json!({"type":"speech.audio.delta","audio":STANDARD.encode(pcm)});
    let done = json!({"type":"speech.audio.done"});
    (
        [(header::CONTENT_TYPE, "text/event-stream")],
        format!("data: {delta}\n\ndata: {done}\n\n"),
    )
        .into_response()
}

#[tokio::test]
#[ignore = "binds a Unix domain socket"]
async fn serve() -> Result<()> {
    let config: Option<Value> = env::var_os("MOCK_WORKER_CONFIG")
        .map(|p| -> Result<_> { Ok(serde_json::from_slice(&fs::read(p)?)?) })
        .transpose()?;
    let backend = config
        .as_ref()
        .map_or(json!("vulkan"), |c| c["backend"].clone());
    let model = config
        .as_ref()
        .map_or(Value::Null, |c| c["models"][0].clone());
    if model["id"] == "kokoro" {
        ensure!(
            model["family"] == "kokoro_tts"
                && model.get("voice_presets").is_none()
                && model.get("default_voice_preset").is_none()
        );
    } else if model["id"] == "qwen3-tts" {
        ensure!(model["family"] == "qwen3_tts");
        if let Some(default) = model["default_voice_preset"].as_str() {
            let preset = &model["voice_presets"][default];
            ensure!(preset["voice_ref"].is_string() && preset["reference_text"].is_string());
        } else if model.get("default_voice_preset").is_some() {
            ensure!(model["default_voice_preset"]["voice_id"].is_string());
            ensure!(model.get("voice_presets").is_none());
        }
    } else if config.is_some() {
        ensure!(model["id"] == "higgs" && model["family"] == "higgs_audio_tts");
    }
    let models = config
        .as_ref()
        .map(|c| c["models"].clone())
        .unwrap_or_else(|| json!([]));
    if models.as_array().is_some_and(|v| v.len() > 1) {
        let cfg = config.as_ref().unwrap();
        ensure!(
            cfg["lazy_load"] == true && cfg["max_loaded_models"].as_u64().is_some_and(|n| n > 0)
        );
    }
    let app = Router::new()
        .route(
            "/health",
            get(move || async move { Json(json!({"backend":backend})) }),
        )
        .route(
            "/v1/models",
            get(move || async move { Json(json!({"data":models})) }),
        )
        .route("/v1/audio/speech", post(speech));

    if let Some(config) = config {
        if let Some(gate) = env::var_os("MOCK_START_GATE") {
            while !Path::new(&gate).exists() {
                sleep(Duration::from_millis(20)).await;
            }
        }
        let socket = config["host"]
            .as_str()
            .and_then(|s| s.strip_prefix("unix:"))
            .context("worker requires a Unix socket")?;
        axum::serve(UnixListener::bind(socket)?, app).await?;
    } else {
        // Direct invocation by cargo test checks the fixture's Unix transport.
        let dir = tempfile::tempdir()?;
        let socket = dir.path().join("worker.sock");
        let listener = UnixListener::bind(&socket)?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .unix_socket(socket)
            .build()?;
        tokio::select! {
            result = axum::serve(listener, app) => result?,
            reply = client.get("http://localhost/health").send() => {
                let body = reply?.error_for_status()?.json::<Value>().await?;
                ensure!(body["backend"] == "vulkan");
            }
        }
    }
    Ok(())
}
