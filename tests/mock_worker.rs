//! End-to-end coverage for worker failure recovery and unload/reload with a
//! local audio.cpp-shaped worker. No GPU or PipeWire session is required.
#![cfg(all(target_os = "linux", feature = "server"))]

#[path = "fixtures/mock_worker.rs"]
mod worker;

use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    fs,
    net::{Ipv4Addr, SocketAddrV4},
    path::Path,
    process::Stdio,
    time::Duration,
};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
    time::{sleep, timeout},
};

fn command(root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_kirika"));
    cmd.env_clear()
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_RUNTIME_DIR", root.join("runtime"))
        .env("MOCK_WORKER_EXE", std::env::current_exe().unwrap())
        .env("MOCK_WORKER_LOG", root.join("requests.jsonl"))
        .env("MOCK_FAIL_MARKER", root.join("failed-once"))
        .env("MOCK_SINK_MARKER", root.join("sink-present"))
        .kill_on_drop(true);
    cmd
}

fn profile(root: &Path) -> Result<()> {
    let config = root.join("config/kirika");
    let voice = root.join("data/kirika/voices/test");
    let bin = root.join("bin");
    let run = root.join("runtime");
    for dir in [&config, &voice, &bin, &run] {
        fs::create_dir_all(dir)?;
    }
    fs::write(root.join("model.gguf"), b"mock model")?;
    fs::write(
        config.join("config.toml"),
        format!(
            "engine = {:?}\nmodel = {:?}\nbackend = \"vulkan\"\ndevice = \"Mock GPU\"\nvoice_dir = {:?}\n",
            root.join("audiocpp_server"),
            root.join("model.gguf"),
            voice
        ),
    )?;
    use std::os::unix::fs::PermissionsExt;
    for (path, script) in [
        (root.join("audiocpp_server"), worker::LAUNCHER),
        (bin.join("pw-play"), "#!/bin/sh\ncat >/dev/null\n"),
        (
            bin.join("wpctl"),
            "#!/bin/sh\n[ -e \"$MOCK_SINK_MARKER\" ]\n",
        ),
    ] {
        fs::write(&path, script)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    fs::write(root.join("sink-present"), b"present")?;
    // A minimal valid reference is only needed by standalone voice loading.
    let mut wav = hound::WavWriter::create(
        voice.join("reference.wav"),
        hound::WavSpec {
            channels: 1,
            sample_rate: 24_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )?;
    for i in 0..24_000 {
        wav.write_sample((4000. * (i as f32 * 0.11).sin()) as i16)?;
    }
    wav.finalize()?;
    fs::write(voice.join("reference.txt"), "A synthetic test voice.")?;
    Ok(())
}

fn configured(root: &Path) -> Command {
    let mut cmd = command(root);
    let mut paths = vec![root.join("bin")];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    if let Ok(path) = std::env::join_paths(paths) {
        cmd.env("PATH", path);
    }
    cmd
}

async fn start(root: &Path, extra: &[&str]) -> Result<(Child, String)> {
    let mut child = configured(root)
        .args(["serve", "--port", "0"])
        .args(extra)
        .stderr(Stdio::piped())
        .spawn()?;
    let mut lines = BufReader::new(child.stderr.take().context("stderr unavailable")?).lines();
    while let Some(line) = timeout(Duration::from_secs(20), lines.next_line()).await?? {
        if let Some(rest) = line.strip_prefix("Kirika listening on http://") {
            let addr = rest
                .split_whitespace()
                .next()
                .unwrap()
                .parse::<SocketAddrV4>()?;
            ensure!(*addr.ip() == Ipv4Addr::LOCALHOST);
            tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
            let port = addr.port().to_string();
            return Ok((child, port));
        }
    }
    anyhow::bail!("mock-backed service failed to listen")
}

async fn cli(root: &Path, port: &str, args: &[&str]) -> Result<Value> {
    let output = configured(root)
        .args(["--port", port])
        .args(args)
        .output()
        .await?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

async fn stop(mut child: Child) -> Result<()> {
    if child.try_wait()?.is_none() {
        child.kill().await?;
    }
    child.wait().await?;
    Ok(())
}

async fn until_state(root: &Path, port: &str, id: &str, state: &str) -> Result<Value> {
    timeout(Duration::from_secs(15), async {
        loop {
            let value = cli(root, port, &["status", id]).await?;
            if value["state"] == state {
                return Ok(value);
            }
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .context("job state timeout")?
}

async fn wait_ready(root: &Path, port: &str) -> Result<()> {
    timeout(Duration::from_secs(15), async {
        loop {
            if cli(root, port, &["status"]).await.is_ok() {
                break;
            }
            sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .context("server readiness timeout")?;
    Ok(())
}

#[tokio::test]
#[ignore = "binds a loopback TCP listener"]
async fn failed_worker_request_preserves_queued_jobs_exactly_once() -> Result<()> {
    let temp = TempDir::new()?;
    profile(temp.path())?;
    let (server, port) = start(temp.path(), &[]).await?;
    wait_ready(temp.path(), &port).await?;
    let run = async {
        let a = cli(temp.path(), &port, &["speak", "--http", "FAIL_ONCE first"]).await?;
        sleep(Duration::from_millis(100)).await;
        let b = cli(
            temp.path(),
            &port,
            &["speak", "--http", "second after recovery"],
        )
        .await?;
        let c = cli(
            temp.path(),
            &port,
            &["speak", "--http", "third after recovery"],
        )
        .await?;
        let failed = until_state(temp.path(), &port, a["id"].as_str().unwrap(), "failed").await?;
        ensure!(failed["diagnostic"] == "worker_rejected", "{failed}");
        ensure!(!failed.to_string().contains("FAIL_ONCE"));
        for job in [&b, &c] {
            let played =
                until_state(temp.path(), &port, job["id"].as_str().unwrap(), "played").await?;
            ensure!(played["state"] == "played", "{played}");
        }
        let requests = fs::read_to_string(temp.path().join("requests.jsonl"))?;
        ensure!(
            requests.matches("second after recovery").count() == 1,
            "{requests}"
        );
        ensure!(
            requests.matches("third after recovery").count() == 1,
            "{requests}"
        );
        Ok::<_, anyhow::Error>(())
    }
    .await;
    stop(server).await?;
    run
}

#[tokio::test]
#[ignore = "binds a loopback TCP listener"]
async fn idle_unload_allows_warmup_and_on_demand_export() -> Result<()> {
    let temp = TempDir::new()?;
    profile(temp.path())?;
    let (server, port) = start(temp.path(), &["--headless", "--idle-unload", "1s"]).await?;
    wait_ready(temp.path(), &port).await?;
    let run = async {
        let initial_wav = temp.path().join("initial.wav");
        let initial = configured(temp.path())
            .args(["--port", &port, "speak", "--http", "--output"])
            .arg(&initial_wav)
            .arg("initial synth")
            .output()
            .await?;
        ensure!(
            initial.status.success(),
            "{}",
            String::from_utf8_lossy(&initial.stderr)
        );
        ensure!(hound::WavReader::open(initial_wav)?.duration() > 0);
        timeout(Duration::from_secs(6), async {
            loop {
                let status = cli(temp.path(), &port, &["status"]).await?;
                if status["model"] == "idle" {
                    break;
                }
                sleep(Duration::from_millis(50)).await;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        let warmup = cli(temp.path(), &port, &["warmup"]).await?;
        ensure!(warmup["model"] == "ready", "{warmup}");
        timeout(Duration::from_secs(6), async {
            loop {
                let status = cli(temp.path(), &port, &["status"]).await?;
                if status["model"] == "idle" {
                    break;
                }
                sleep(Duration::from_millis(50)).await;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        let output = temp.path().join("after-unload.wav");
        let result = configured(temp.path())
            .args(["speak", "--http", "--output"])
            .arg(&output)
            .args(["standalone after idle", "--port", &port])
            .output()
            .await?;
        ensure!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let mut reader = hound::WavReader::open(&output)?;
        ensure!(reader.spec().sample_rate == 24_000 && reader.duration() > 0);
        ensure!(
            reader
                .samples::<i16>()
                .any(|sample| sample.is_ok_and(|s| s.unsigned_abs() > 100))
        );
        ensure!(output.is_file());
        Ok::<_, anyhow::Error>(())
    }
    .await;
    stop(server).await?;
    run
}

#[tokio::test]
#[ignore = "binds a loopback TCP listener"]
async fn interrupted_export_reports_cancellation_and_preserves_the_next_job() -> Result<()> {
    let temp = TempDir::new()?;
    let root = temp.path();
    profile(root)?;
    let (server, port) = start(root, &["--headless"]).await?;
    wait_ready(root, &port).await?;
    let output = root.join("interrupted.wav");
    // Flush the first segment to the client before blocking on the second.
    let text = format!(
        "{}. CANCEL_DURING_EXPORT second segment.",
        "word ".repeat(45)
    );
    let download = configured(root)
        .args(["--port", &port, "speak", "--http", "--output"])
        .arg(&output)
        .arg(text)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    timeout(Duration::from_secs(4), async {
        while !fs::read_to_string(root.join("requests.jsonl"))?.contains("CANCEL_DURING_EXPORT") {
            sleep(Duration::from_millis(20)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    let queue = cli(root, &port, &["queue"]).await?;
    let id = queue["active"]["id"]
        .as_str()
        .context("missing active export")?;
    let cancelled = cli(root, &port, &["cancel", id]).await?;
    ensure!(cancelled["state"] == "cancelled");
    let result = timeout(Duration::from_secs(5), download.wait_with_output()).await??;
    ensure!(!result.status.success() && !output.exists());
    let job: Value = serde_json::from_slice(&result.stdout)
        .with_context(|| String::from_utf8_lossy(&result.stderr).to_string())?;
    ensure!(job["id"] == id && job["state"] == "cancelled", "{job}");
    let next = cli(
        root,
        &port,
        &[
            "speak",
            "--http",
            "--output",
            output.to_str().unwrap(),
            "Next.",
        ],
    )
    .await?;
    ensure!(next["state"] == "streamed" && output.is_file(), "{next}");
    stop(server).await
}

#[tokio::test]
#[ignore = "binds a Unix domain socket"]
async fn standalone_long_speech_with_cue_writes_one_valid_wav() -> Result<()> {
    let temp = TempDir::new()?;
    profile(temp.path())?;
    let output = temp.path().join("long.wav");
    let text = "A long sentence for multiple worker requests. ".repeat(45);
    let result = configured(temp.path())
        .args(["speak", "--sfx", "laughter", "--output"])
        .arg(&output)
        .arg(text)
        .output()
        .await?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let reader = hound::WavReader::open(&output)?;
    ensure!(reader.spec().sample_rate == 24_000 && reader.duration() > 24_000);
    let log = fs::read_to_string(temp.path().join("requests.jsonl"))?;
    ensure!(
        log.lines().count() > 1,
        "expected split worker requests: {log}"
    );
    ensure!(
        log.matches("laughter").count() == 1,
        "cue should occur once: {log}"
    );
    let before = fs::read(&output)?;
    let again = configured(temp.path())
        .args(["speak", "--sfx", "laughter", "--output"])
        .arg(&output)
        .arg("Must not clobber the first render.")
        .output()
        .await?;
    ensure!(!again.status.success(), "existing output was clobbered");
    ensure!(fs::read(&output)? == before, "existing output changed");
    Ok(())
}

#[tokio::test]
#[ignore = "binds a loopback TCP listener"]
async fn audio_recovery_restores_readiness_while_file_jobs_are_busy() -> Result<()> {
    let temp = TempDir::new()?;
    profile(temp.path())?;
    fs::remove_file(temp.path().join("sink-present"))?;
    let (server, port) = start(temp.path(), &[]).await?;
    let client = reqwest::Client::new();
    let token = fs::read_to_string(temp.path().join("config/kirika/token"))?;
    let ready_url = format!("http://127.0.0.1:{port}/ready");
    let (initial_status, body) = timeout(Duration::from_secs(10), async {
        loop {
            let response = client
                .get(&ready_url)
                .bearer_auth(token.trim())
                .send()
                .await?;
            let status = response.status();
            let body: Value = response.json().await?;
            if body["model"] == "ready" {
                return Ok::<_, anyhow::Error>((status, body));
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await??;
    ensure!(initial_status == reqwest::StatusCode::SERVICE_UNAVAILABLE);
    ensure!(body["model"] == "ready", "{body}");
    ensure!(
        body["ready"] == false && body["destinations"]["server"] == false,
        "{body}"
    );

    fs::write(temp.path().join("sink-present"), b"present")?;
    let mut jobs = Vec::new();
    let mut ready_while_busy = false;
    for n in 0..16 {
        let output = temp.path().join(format!("busy-{n}.wav"));
        jobs.push(
            configured(temp.path())
                .args(["--port", &port, "speak", "--http", "--output"])
                .arg(&output)
                .arg(format!("BUSY_TRAFFIC short job {n}"))
                .stdout(Stdio::null())
                .spawn()?,
        );
        let response = client
            .get(&ready_url)
            .bearer_auth(token.trim())
            .send()
            .await?;
        let success = response.status().is_success();
        let body: Value = response.json().await?;
        if success
            && body["ready"] == true
            && body["destinations"]["server"] == true
            && body["depth"].as_u64().unwrap_or(0) > 0
        {
            ready_while_busy = true;
        }
        sleep(Duration::from_millis(200)).await;
    }
    for mut job in jobs {
        let status = timeout(Duration::from_secs(10), job.wait()).await??;
        ensure!(status.success(), "file job failed: {status}");
    }
    for n in 0..16 {
        let wav = hound::WavReader::open(temp.path().join(format!("busy-{n}.wav")))?;
        ensure!(wav.spec().sample_rate == 24_000 && wav.duration() > 0);
    }
    ensure!(
        ready_while_busy,
        "server readiness did not recover while file work was queued"
    );
    stop(server).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "binds a Unix domain socket"]
async fn headless_setup_preserves_the_external_worker_and_model() -> Result<()> {
    let tmp = TempDir::new()?;
    let root = tmp.path();
    profile(root)?;
    let model = root.join("model.gguf");
    fs::write(&model, b"GGUF synthetic test file with no weights")?;
    let home = root.join("app");
    let command = || {
        let mut c = configured(root);
        c.env("HOME", root).arg("--home").arg(&home);
        c
    };
    let out = command()
        .args(["setup", "--yes", "--portable", "--headless", "--engine"])
        .arg(root.join("audiocpp_server"))
        .arg("--model")
        .arg(&model)
        .output()
        .await?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let voice = home.join("voices/test/reference.wav");
    ensure!(voice.is_file() && home.join("config/token").is_file());
    let out = command()
        .args(["uninstall", "--purge", "--yes"])
        .output()
        .await?;
    ensure!(!out.status.success() && voice.is_file() && home.join("bin/kirika").exists());
    let out = command()
        .args(["uninstall", "--purge", "--yes", "--confirm-voices"])
        .output()
        .await?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    ensure!(!voice.exists() && !home.join("config/token").exists());
    ensure!(root.join("audiocpp_server").is_file() && model.is_file());
    Ok(())
}
