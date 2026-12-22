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
    --version) printf 'mock audio.cpp\nbackends:vulkan\n' ;;
    --backend)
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
    let frames = if input.starts_with("Good morning.") {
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
    let app = Router::new()
        .route("/health", get(async || Json(json!({"backend":"vulkan"}))))
        .route(
            "/v1/models",
            get(async || {
                Json(json!({"data":[{
                    "id":"higgs","family":"higgs_audio_tts","task":"tts","device":0
                }]}))
            }),
        )
        .route("/v1/audio/speech", post(speech));

    if let Some(path) = env::var_os("MOCK_WORKER_CONFIG") {
        let config: Value = serde_json::from_slice(&fs::read(path)?)?;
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
