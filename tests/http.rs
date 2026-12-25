//! End-to-end tests of the installed command shape over TCP.
use anyhow::{Context, Result, ensure};
use serde_json::Value;
#[cfg(feature = "server")]
use std::path::PathBuf;
use std::{
    net::{Ipv4Addr, SocketAddrV4},
    path::Path,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
    time::{Instant, sleep, timeout},
};

#[cfg(all(target_os = "linux", feature = "agent-tests"))]
#[path = "http/agents.rs"]
mod agents;
#[path = "http/config.rs"]
mod config;
#[cfg(all(target_os = "linux", feature = "server"))]
#[path = "http/lifecycle.rs"]
mod lifecycle;
#[path = "http/mcp.rs"]
mod mcp;

#[cfg(feature = "server")]
fn config_root() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".config"))
}

fn kirika(config: &Path) -> Command {
    configured(env!("CARGO_BIN_EXE_kirika"), config)
}

// The client-only tests can exercise the real protocol with a separate desktop binary.
fn simulator(config: &Path) -> Command {
    #[cfg(feature = "server")]
    let mut command = kirika(config);
    #[cfg(not(feature = "server"))]
    let mut command = configured(
        std::env::var_os("KIRIKA_TEST_SERVER_BIN")
            .expect("set KIRIKA_TEST_SERVER_BIN to a full Kirika build for simulator tests"),
        config,
    );
    command.args(["serve", "simulate"]);
    command
}

fn configured(binary: impl AsRef<std::ffi::OsStr>, config: &Path) -> Command {
    let mut command = Command::new(binary);
    command
        .env_remove("KIRIKA_HOME")
        .env_remove("KIRIKA_MODEL")
        .env_remove("KIRIKA_MODELS_DIR")
        .env("XDG_CONFIG_HOME", config)
        .env("XDG_STATE_HOME", config.join("state"))
        .env("XDG_CACHE_HOME", config.join("cache"))
        .env("XDG_DATA_HOME", config.join("data"))
        .env_remove("KIRIKA_SERVER")
        .env_remove("KIRIKA_PLAYBACK")
        .env_remove("KIRIKA_TOKEN_FILE")
        .kill_on_drop(true);
    command
}

async fn start(config: &Path) -> Result<(Child, String)> {
    listen(simulator(config).args(["--synthesis-ms", "100", "--playback-ms", "200"])).await
}

async fn listen(command: &mut Command) -> Result<(Child, String)> {
    listen_at(command, "0").await
}

async fn listen_at(command: &mut Command, port: &str) -> Result<(Child, String)> {
    listen_on(command, Ipv4Addr::LOCALHOST, port).await
}

async fn listen_on(
    command: &mut Command,
    expected: Ipv4Addr,
    port: &str,
) -> Result<(Child, String)> {
    let mut child = command
        .args(["--port", port])
        .stderr(Stdio::piped())
        .spawn()?;
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    while let Some(line) = lines.next_line().await? {
        if let Some(address) = line.strip_prefix("Kirika listening on http://") {
            let socket = address
                .split_whitespace()
                .next()
                .unwrap()
                .parse::<SocketAddrV4>()?;
            assert_eq!(*socket.ip(), expected);
            // Continue draining the pipe across warm-up and worker restarts.
            tokio::spawn(async move {
                while let Ok(Some(line)) = lines.next_line().await {
                    eprintln!("{line}");
                }
            });
            return Ok((child, socket.port().to_string()));
        }
        eprintln!("{line}");
    }
    anyhow::bail!("listener did not start")
}

// Both live tests need exclusive access to the configured GPU.
#[cfg(feature = "server")]
static GPU: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(feature = "server")]
async fn ready(server: &mut Child, config: &Path, port: &str) -> Result<()> {
    loop {
        ensure!(
            server.try_wait()?.is_none(),
            "live server exited before readiness"
        );
        if let Ok(ready) = cli(config, port, &["status"]).await {
            assert_eq!(ready["mode"], "live");
            assert_eq!(ready["output"], "isolated");
            assert_eq!(ready["fallback_cache"], "ready");
            break;
        }
        sleep(Duration::from_millis(200)).await;
    }
    Ok(())
}

#[cfg(feature = "server")]
async fn notification(
    config: &Path,
    port: &str,
    output: &Path,
    speech_args: &[&str],
    fallback: bool,
) -> Result<()> {
    let response = kirika(config)
        .args(["speak", "--http", "--port", port])
        .args(speech_args)
        .output()
        .await?;
    assert_eq!(response.status.success(), !fallback);
    let receipt: Value = serde_json::from_slice(&response.stdout)?;
    let id = receipt["id"].as_str().context("missing job id")?;
    loop {
        let status = cli(config, port, &["status", id]).await?;
        if matches!(status["state"].as_str(), Some("played" | "failed")) {
            eprintln!("{status}");
            assert_eq!(status["state"], if fallback { "failed" } else { "played" });
            assert_eq!(status["fallback_played"], fallback);
            assert_eq!(status["pipewire_xruns"], 0);
            assert!(status["pipewire_ms"].as_f64().is_some_and(|ms| ms > 0.));
            if fallback {
                assert_eq!(status["synthesis_ms"], 0.);
                assert_eq!(status["error"], "invalid_text");
            } else {
                assert!(
                    status["first_pcm_ms"].as_f64().unwrap()
                        < status["synthesis_ms"].as_f64().unwrap()
                );
            }
            break;
        }
        sleep(Duration::from_millis(100)).await;
    }
    let suffix = if fallback { "error" } else { "1" };
    let mut wav = hound::WavReader::open(output.join(format!("{id}-{suffix}.wav")))?;
    assert_eq!(wav.spec().sample_rate, 24000);
    assert!(
        wav.samples::<i16>()
            .any(|s| s.is_ok_and(|s| s.unsigned_abs() >= 328))
    );
    Ok(())
}

#[cfg(feature = "server")]
#[tokio::test]
#[ignore = "requires an initialized Higgs test voice, GPU, PipeWire and loopback"]
async fn live_http_speech_and_cached_error() -> Result<()> {
    let _gpu = GPU.lock().await;
    let config = config_root();
    let tmp = tempfile::tempdir()?;
    let output = tmp.path().join("recordings");
    let (mut server, port) = listen(
        // Only this opt-in server uses the installed desktop data and cache.
        Command::new(env!("CARGO_BIN_EXE_kirika"))
            .env_remove("KIRIKA_HOME")
            .env("XDG_CONFIG_HOME", &config)
            .kill_on_drop(true)
            .args(["serve", "--isolated-dir"])
            .arg(&output),
    )
    .await?;
    let test = async {
        ready(&mut server, &config, &port).await?;
        for (message, fallback) in [
            ("All twelve tests passed.", false),
            ("テストが12件すべて成功しました。", false),
            ("　", true),
        ] {
            notification(&config, &port, &output, &[message], fallback).await?;
        }
        Ok::<_, anyhow::Error>(())
    };
    let result = timeout(Duration::from_secs(180), test).await;
    stop(server).await?;
    result?
}

async fn signal(pid: u32, kind: &str) -> Result<()> {
    ensure!(
        Command::new("kill")
            .arg(kind)
            .arg(pid.to_string())
            .status()
            .await?
            .success()
    );
    Ok(())
}

async fn stop(mut server: Child) -> Result<()> {
    signal(server.id().context("missing server PID")?, "-TERM").await?;
    ensure!(server.wait().await?.success());
    Ok(())
}

async fn cli(dir: &Path, port: &str, args: &[&str]) -> Result<Value> {
    let result = kirika(dir)
        .args(["--port", port])
        .args(args)
        .output()
        .await?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(serde_json::from_slice(&result.stdout)?)
}

#[tokio::test]
#[ignore = "briefly binds an authenticated simulator to all IPv4 interfaces"]
async fn wildcard_bind_keeps_auth_and_local_clients() -> Result<()> {
    timeout(Duration::from_secs(10), async {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let (server, port) = listen_on(
            simulator(root).args(["--bind", "0.0.0.0"]),
            Ipv4Addr::UNSPECIFIED,
            "0",
        )
        .await?;
        // Linux routes 127/8 locally. A socket bound just to 127.0.0.1 cannot answer here.
        let url = format!("http://127.0.0.2:{port}/v1/speak");
        let client = reqwest::Client::builder().no_proxy().build()?;
        let post = || {
            client
                .post(&url)
                .json(&serde_json::json!({"text":"Test notification."}))
        };
        assert_eq!(post().send().await?.status(), 401);
        let token = std::fs::read_to_string(root.join("kirika/token"))?;
        let authorized = || post().bearer_auth(token.trim());
        assert_eq!(
            authorized()
                .header("Origin", "https://example.org")
                .send()
                .await?
                .status(),
            403
        );
        let response = authorized().send().await?;
        assert_eq!(response.status(), 202);
        let receipt: Value = response.json().await?;
        let id = receipt["id"].as_str().context("missing job ID")?;
        assert_eq!(cli(root, &port, &["status", id]).await?["id"], id);
        stop(server).await
    })
    .await?
}

#[tokio::test]
#[ignore = "requires permission to bind a loopback TCP socket"]
async fn loopback_cli_and_restart() -> Result<()> {
    timeout(Duration::from_secs(10), async {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        let (server, port) = start(dir).await?;
        assert_eq!(cli(dir, &port, &["status"]).await?["mode"], "simulated");
        let second = simulator(dir).args(["--port", "0"]).output().await?;
        assert!(!second.status.success());
        assert!(String::from_utf8_lossy(&second.stderr).contains("worker lock"));

        let args = [
            "speak",
            "--http",
            "--event-id",
            "build-1",
            "All twelve tests passed.",
        ];
        let start_time = Instant::now();
        let first = cli(dir, &port, &args).await?;
        eprintln!("CLI acknowledgement in {:?}", start_time.elapsed());
        assert_eq!(first["state"], "queued");
        let next = cli(dir, &port, &["speak", "--http", "テストが成功しました。"]).await?;
        let replay = cli(
            dir,
            &port,
            &[
                "notify",
                "--event-id",
                "build-1",
                "All twelve tests passed.",
            ],
        )
        .await?;
        assert_eq!(replay["id"], first["id"]);
        assert_eq!(replay["replayed"], true);
        let id = next["id"].as_str().unwrap();
        loop {
            let status = cli(dir, &port, &["status", id]).await?;
            if status["state"] == "played" {
                eprintln!("Second job: {status}");
                assert!(status["queue_wait_ms"].as_f64().unwrap() > 0.);
                assert!(status["synthesis_ms"].as_f64().unwrap() >= 100.);
                assert!(status["playback_ms"].as_f64().unwrap() >= 200.);
                break;
            }
            sleep(Duration::from_millis(40)).await;
        }
        let pending = cli(dir, &port, &["speak", "--http", "pending"]).await?;
        stop(server).await?;
        let (server, port) = start(dir).await?;
        for old in [&first, &pending] {
            let result = kirika(dir)
                .args(["status", "--port", &port, old["id"].as_str().unwrap()])
                .output()
                .await?;
            assert!(!result.status.success());
            assert_eq!(
                serde_json::from_slice::<Value>(&result.stdout)?["error"],
                "unknown_job"
            );
        }
        let fresh = cli(dir, &port, &args).await?;
        assert_ne!(fresh["id"], first["id"]);
        assert_eq!(fresh["replayed"], false);
        stop(server).await
    })
    .await?
}
