//! End-to-end coverage for worker failure recovery and unload/reload with a
//! local audio.cpp-shaped worker. No GPU or PipeWire session is required.
#![cfg(all(target_os = "linux", feature = "server"))]

#[path = "fixtures/gguf.rs"]
mod gguf;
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
    model_file(&root.join("model.gguf"), "higgs_audio_tts")?;
    fs::write(
        config.join("config.toml"),
        format!(
            "model_family = 'higgs'\nengine = {:?}\nmodel = {:?}\nbackend = \"vulkan\"\ndevice = \"Mock GPU\"\nvoice_dir = {:?}\n",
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
    start_with(&mut configured(root), extra).await
}

async fn start_with(cmd: &mut Command, extra: &[&str]) -> Result<(Child, String)> {
    let mut child = cmd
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
async fn server_discovers_pipewire_without_a_desktop_environment_and_respects_overrides()
-> Result<()> {
    let temp = TempDir::new()?;
    let root = temp.path();
    profile(root)?;
    for program in ["wpctl", "pw-play"] {
        fs::write(
            root.join("bin").join(program),
            r#"#!/bin/sh
[ "${PIPEWIRE_RUNTIME_DIR-${XDG_RUNTIME_DIR}}" = "$EXPECTED_RUNTIME" ] || exit 1
if [ "$1" = "--raw" ]; then cat >/dev/null; fi
"#,
        )?;
    }
    let default = format!("/run/user/{}", rustix::process::geteuid().as_raw());
    for (xdg, pipewire, expected) in [
        (None, None, default.as_str()),
        (Some("/xdg"), None, "/xdg"),
        (None, Some("/pipewire"), "/pipewire"),
    ] {
        let mut cmd = configured(root);
        cmd.env_remove("XDG_RUNTIME_DIR")
            .env("EXPECTED_RUNTIME", expected);
        if let Some(dir) = xdg {
            cmd.env("XDG_RUNTIME_DIR", dir);
        }
        if let Some(dir) = pipewire {
            cmd.env("PIPEWIRE_RUNTIME_DIR", dir);
        }
        let (server, port) = start_with(&mut cmd, &[]).await?;
        wait_ready(root, &port).await?;
        stop(server).await?;
    }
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
    model_file(&model, "higgs_audio_tts")?;
    let home = root.join("app");
    let command = || {
        let mut c = configured(root);
        c.env("HOME", root).arg("--home").arg(&home);
        c
    };
    let out = command()
        .args(["setup", "headless", "--yes", "--portable", "--engine"])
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
    let config = home.join("config/config.toml");
    let previous = fs::read(&config)?;
    let original_voice = fs::read(&voice)?;
    let repair = command().arg("repair").output().await?;
    ensure!(
        repair.status.success(),
        "{}",
        String::from_utf8_lossy(&repair.stderr)
    );
    assert_eq!(fs::read(&config)?, previous);
    assert_eq!(fs::read(&voice)?, original_voice);
    // The optional importer may already have been installed separately.
    // No repeated setup should need curl for these existing components.
    let import = home.join("import");
    fs::create_dir_all(import.join("onnxruntime/lib"))?;
    for file in [
        "onnxruntime/lib/libonnxruntime.so",
        "model.int8.onnx",
        "tokens.txt",
        "silero-v5.onnx",
    ] {
        fs::write(import.join(file), "external")?;
    }
    let curl = root.join("bin/curl");
    fs::write(&curl, "#!/bin/sh\ntouch \"$HOME/downloaded\"\nexit 1\n")?;
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&curl, fs::Permissions::from_mode(0o700))?;
    for extra in [vec!["--with-import"], vec![]] {
        let again = command()
            .args(["setup", "--yes", "--models-dir"])
            .arg(root)
            .args(extra)
            .output()
            .await?;
        ensure!(
            again.status.success(),
            "{}",
            String::from_utf8_lossy(&again.stderr)
        );
        assert_eq!(fs::read(&config)?, previous);
        assert!(!root.join("downloaded").exists());
    }
    let kokoro = root.join("small.gguf");
    model_file(&kokoro, "kokoro_tts")?;
    let change = || {
        let mut c = command();
        c.args(["setup", "--backend", "cpu", "--model"])
            .arg(&kokoro)
            .arg("--yes");
        c
    };
    let preferences = home.join("config/notifications.toml");
    fs::write(&preferences, "invalid TOML =")?;
    let failure = change().output().await?;
    ensure!(!failure.status.success() && fs::read(&config)? == previous);
    ensure!(
        String::from_utf8_lossy(&failure.stdout).contains("notifications_config [failed]"),
        "{}",
        String::from_utf8_lossy(&failure.stderr)
    );
    fs::remove_file(preferences)?;
    let success = change().output().await?;
    ensure!(
        success.status.success(),
        "{}",
        String::from_utf8_lossy(&success.stderr)
    );
    ensure!(fs::read_to_string(&config)?.contains("model_family = \"kokoro\"") && voice.is_file());
    let receipt: Value = serde_json::from_slice(&fs::read(home.join("state/installation.json"))?)?;
    assert_eq!(receipt["model_family"], "kokoro");
    fs::remove_file(&config)?;
    let recovered = command()
        .args(["setup", "--yes", "--backend", "cpu", "--engine"])
        .arg(root.join("audiocpp_server"))
        .output()
        .await?;
    ensure!(
        recovered.status.success(),
        "{}",
        String::from_utf8_lossy(&recovered.stderr)
    );
    let saved = fs::read_to_string(&config)?;
    ensure!(saved.contains("model_family = \"kokoro\"") && saved.contains("small.gguf"));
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
    assert_eq!(
        fs::read_to_string(import.join("model.int8.onnx"))?,
        "external"
    );
    Ok(())
}

fn model_file(path: &Path, family: &str) -> Result<()> {
    fs::write(path, gguf::tagged(family))?;
    Ok(())
}

#[tokio::test]
#[ignore = "binds a Unix socket"]
async fn configure_only_checks_the_selected_mode_without_installing() -> Result<()> {
    let tmp = TempDir::new()?;
    let root = tmp.path();
    profile(root)?;
    let home = root.join("manual");
    let model = root.join("model.gguf");
    model_file(&model, "higgs_audio_tts")?;
    let run = |mode: &str| {
        let mut cmd = configured(root);
        cmd.arg("--home")
            .arg(&home)
            .args(["setup", mode, "--configure-only"]);
        cmd
    };
    let config = home.join("config/config.toml");
    let first = run("headless")
        .args(["--backend", "vulkan", "--vulkan-engine"])
        .arg(root.join("audiocpp_server"))
        .arg("--model")
        .arg(&model)
        .output()
        .await?;
    ensure!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let saved = fs::read(&config)?;
    let voice = home.join("voices/test");
    let wav = fs::read(voice.join("reference.wav"))?;
    let metadata: toml::Value = toml::from_str(&fs::read_to_string(voice.join("voice.toml"))?)?;
    assert_eq!(metadata["origin"]["seed"].as_integer(), Some(42));
    assert!(home.join("config/token").is_file());
    assert!(home.join("cache/errors").is_dir());
    assert!(!home.join("state/installation.json").exists());
    assert!(!home.join("bin").exists());
    assert!(!home.join("models").exists());
    assert!(!home.join("engines").exists());

    fs::remove_file(root.join("sink-present"))?;
    let invalid = run("local").args(["--backend", "cpu"]).output().await?;
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stdout).contains("desktop_pipewire [failed]"));
    assert_eq!(fs::read(&config)?, saved);
    let unknown = run("headless")
        .args(["--voice", "unknown"])
        .output()
        .await?;
    assert!(!unknown.status.success());
    assert!(!home.join("voices/unknown").exists());
    assert_eq!(fs::read(&config)?, saved);
    let again = run("headless").args(["--backend", "cpu"]).output().await?;
    ensure!(
        again.status.success(),
        "{}",
        String::from_utf8_lossy(&again.stderr)
    );
    assert_eq!(fs::read(voice.join("reference.wav"))?, wav);
    assert!(fs::read_to_string(config)?.contains("backend = \"cpu\""));
    assert_eq!(
        fs::read_to_string(root.join("requests.jsonl"))?
            .matches("Good morning.")
            .count(),
        1
    );
    Ok(())
}

#[tokio::test]
#[ignore = "binds Unix and loopback sockets"]
async fn switch_families_and_keep_the_original_voice() -> Result<()> {
    let tmp = TempDir::new()?;
    let root = tmp.path();
    profile(root)?;
    let path = root.join("config/kirika/config.toml");
    let saved = fs::read(&path)?;
    let reference = root.join("data/kirika/voices/test/reference.wav");
    let original = fs::read(&reference)?;
    let new = root.join("renamed.gguf");
    model_file(&new, "kokoro_tts")?;
    model_file(&root.join("model.gguf"), "higgs_audio_tts")?;
    let switch = || {
        let mut cmd = configured(root);
        cmd.args([
            "setup",
            "headless",
            "--configure-only",
            "--backend",
            "cpu",
            "--voice",
            "af_bella",
            "--languages",
            "en,ja",
            "--language-voice",
            "ja=jm_kumo",
            "--model",
        ])
        .arg(&new);
        cmd
    };
    let mismatch = switch().args(["--model-family", "higgs"]).output().await?;
    ensure!(!mismatch.status.success() && fs::read(&path)? == saved);
    let failed = switch().env("MOCK_NO_KOKORO", "1").output().await?;
    ensure!(!failed.status.success() && fs::read(&path)? == saved);
    let failed_probe = switch().env("MOCK_NO_JAPANESE", "1").output().await?;
    ensure!(!failed_probe.status.success() && fs::read(&path)? == saved);
    ensure!(String::from_utf8_lossy(&failed_probe.stderr).contains("Speech test for ja failed"));
    let out = switch().output().await?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let config = fs::read_to_string(&path)?;
    ensure!(config.contains("kokoro") && !config.contains("Mock GPU"));
    let (server, port) = start(root, &[]).await?;
    wait_ready(root, &port).await?;
    let info = cli(root, &port, &["status"]).await?;
    ensure!(
        info["backend"] == "cpu" && info["model_family"] == "kokoro",
        "{info}"
    );
    let catalog = cli(root, &port, &["voices", "list"]).await?;
    ensure!(
        catalog["default_voice"] == "af_bella" && catalog["voices"].as_array().unwrap().len() == 54
    );
    ensure!(catalog["languages"]["jf_alpha"] == "ja");
    ensure!(catalog["language_voices"]["ja"] == "jm_kumo");
    let japanese = "先生帰るまでにお酒が抜けるかしら";
    let out = configured(root)
        .args(["speak", "--http", "--port", &port, "--output"])
        .arg(root.join("japanese.wav"))
        .arg(japanese)
        .output()
        .await?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = configured(root)
        .args([
            "speak",
            "--http",
            "--port",
            &port,
            "--emotion",
            "awe",
            "Unsupported delivery",
        ])
        .output()
        .await?;
    ensure!(!out.status.success());
    let dest = root.join("voice.wav");
    let out = configured(root)
        .args([
            "speak", "--http", "--port", &port, "--voice", "am_echo", "--output",
        ])
        .arg(&dest)
        .arg("Kokoro test")
        .output()
        .await?;
    ensure!(
        out.status.success() && dest.is_file(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    stop(server).await?;
    let log = fs::read_to_string(root.join("requests.jsonl"))?;
    ensure!(!log.contains("Unsupported delivery"));
    let automatic: Value =
        serde_json::from_str(log.lines().find(|l| l.contains(japanese)).unwrap())?;
    ensure!(automatic["voice"] == "jm_kumo");
    let probe: Value = serde_json::from_str(
        log.lines()
            .find(|l| l.contains("テストがすべて成功しました。"))
            .unwrap(),
    )?;
    ensure!(probe["voice"] == "jm_kumo");
    let req: Value =
        serde_json::from_str(log.lines().find(|l| l.contains("Kokoro test")).unwrap())?;
    ensure!(req["voice"] == "am_echo" && req["model"] == "kokoro");
    let restored = configured(root)
        .args([
            "setup",
            "headless",
            "--configure-only",
            "--backend",
            "gpu",
            "--model",
        ])
        .arg(root.join("model.gguf"))
        .output()
        .await?;
    ensure!(
        restored.status.success(),
        "{}",
        String::from_utf8_lossy(&restored.stderr)
    );
    ensure!(
        fs::read(reference)? == original
            && fs::read_to_string(path)?.contains("model_family = \"higgs\"")
    );
    Ok(())
}

#[path = "fixtures/mcp.rs"]
mod mcp;

#[tokio::test]
#[ignore = "binds a loopback TCP listener and Unix sockets"]
async fn mcp_reconnect_waits_for_the_worker_but_queue_access_needs_no_audio() -> Result<()> {
    use mcp::Adapter;
    use serde_json::json;
    let tmp = TempDir::new()?;
    let root = tmp.path();
    profile(root)?;
    fs::remove_file(root.join("sink-present"))?;
    let gate = root.join("start-worker");
    let port = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
        .local_addr()?
        .port()
        .to_string();
    let launch = || {
        let mut cmd = configured(root);
        cmd.env("MOCK_START_GATE", &gate)
            .args(["mcp", "--port", &port]);
        cmd
    };
    let version = "2025-11-25";
    let mut control = Adapter::launch(&mut launch(), version).await?;
    let mut client = Adapter::launch(launch().args(["--playback", "client"]), version).await?;
    let mut desktop = Adapter::launch(&mut launch(), version).await?;
    let result = timeout(Duration::from_secs(15), async {
        // HTTP is listening, but the mock worker cannot finish loading yet.
        control.call("speech_queue", json!({}), false).await?;
        let mut speech =
            std::pin::pin!(client.call("speak", json!({"text":"After warmup"}), false));
        ensure!(
            timeout(Duration::from_millis(300), &mut speech)
                .await
                .is_err()
        );
        fs::write(&gate, [])?;
        let job = speech.await?;
        ensure!(job["state"] == "played", "{job}");

        // An adapter waiting for desktop playback must release the startup lock.
        let mut speech = std::pin::pin!(desktop.call(
            "speak",
            json!({"text":"After recovery","wait":true}),
            false
        ));
        ensure!(
            timeout(Duration::from_millis(300), &mut speech)
                .await
                .is_err()
        );
        control.call("list_voices", json!({}), false).await?;
        sleep(Duration::from_millis(2100)).await;
        fs::write(root.join("sink-present"), [])?;
        ensure!(speech.await?["state"] == "played");
        let log = fs::read_to_string(root.join("state/kirika/service.log"))?;
        ensure!(
            log.matches("PipeWire output unavailable").count() == 1,
            "{log}"
        );
        let requests = fs::read_to_string(root.join("requests.jsonl"))?;
        for message in ["After warmup", "After recovery"] {
            ensure!(requests.matches(message).count() == 1);
        }
        Ok::<_, anyhow::Error>(())
    })
    .await;
    let stopped = configured(root).arg("shutdown").status().await?;
    result??;
    ensure!(stopped.success());
    control.close().await?;
    client.close().await?;
    desktop.close().await
}

#[tokio::test]
#[ignore = "binds a loopback TCP listener and Unix sockets"]
async fn concurrent_mcp_sessions_share_one_detached_service() -> Result<()> {
    use mcp::Adapter;
    use serde_json::json;

    let temp = TempDir::new()?;
    let root = temp.path();
    profile(root)?;
    let port = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
        .local_addr()?
        .port()
        .to_string();
    let log = root.join("state/kirika/service.log");
    let launch = || {
        let mut cmd = configured(root);
        cmd.args(["mcp", "--port", &port]);
        cmd
    };
    let version = "2025-11-25";
    for cmd in [
        launch().arg("--no-start"),
        launch().env("KIRIKA_SERVER", "127.0.0.1"),
        launch().arg("--token-file").arg(root.join("private")),
    ] {
        let mut adapter = Adapter::launch(cmd, version).await?;
        let error = adapter.call("list_voices", json!({}), true).await?;
        assert_eq!(error["error"], "credential_unavailable");
        adapter.close().await?;
        assert!(!log.exists());
    }
    let mut a = Adapter::launch(&mut launch(), version).await?;
    let mut b = Adapter::launch(&mut launch(), version).await?;
    a.rpc("tools/list", json!({})).await?;
    assert!(!log.exists());
    let run = timeout(Duration::from_secs(30), async {
        let (voices, receipt) = tokio::try_join!(
            a.call("list_voices", json!({}), false),
            b.call("speak", json!({"text":"Shared server","wait":true}), false)
        )?;
        ensure!(voices["default_voice"] == "test", "{voices}");
        ensure!(receipt["state"] == "played", "{receipt}");
        a.close().await?;
        b.close().await?;
        let status = cli(root, &port, &["status"]).await?;
        ensure!(status["ready"] == true);
        let text = fs::read_to_string(&log)?;
        ensure!(
            text.matches("Kirika listening").count() == 1 && !text.contains("worker lock"),
            "{text}"
        );
        Ok::<_, anyhow::Error>(())
    })
    .await;
    let stopped = configured(root).arg("shutdown").status().await?;
    run??;
    ensure!(stopped.success());
    ensure!(std::net::TcpStream::connect(("127.0.0.1", port.parse()?)).is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "binds a loopback TCP listener and Unix sockets"]
async fn setup_persists_manual_and_on_demand_startup_in_a_custom_home() -> Result<()> {
    use mcp::Adapter;
    use serde_json::json;
    let temp = TempDir::new()?;
    let root = temp.path();
    profile(root)?;
    let model = root.join("model.gguf");
    model_file(&model, "higgs_audio_tts")?;
    let home = root.join("app");
    let command = || {
        let mut cmd = configured(root);
        cmd.env("HOME", root).arg("--home").arg(&home);
        cmd
    };
    let port = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
        .local_addr()?
        .port()
        .to_string();
    let log = home.join("logs/service.log");
    for mode in ["manual", "on-demand"] {
        let out = command()
            .args([
                "setup",
                "--yes",
                "--portable",
                "--headless",
                "--startup",
                mode,
                "--engine",
            ])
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
        let mut adapter =
            Adapter::launch(command().args(["mcp", "--port", &port]), "2025-11-25").await?;
        let response = adapter
            .call("list_voices", json!({}), mode == "manual")
            .await?;
        adapter.close().await?;
        if mode == "manual" {
            assert_eq!(response["error"], "service_unreachable");
            assert!(!log.exists());
        } else {
            let status = command().args(["status", "--port", &port]).output().await?;
            ensure!(command().arg("shutdown").status().await?.success());
            assert!(log.is_file());
            assert_eq!(
                serde_json::from_slice::<Value>(&status.stdout)?["output"],
                "headless"
            );
        }
    }
    Ok(())
}

#[tokio::test]
#[ignore = "probes a loopback TCP port"]
async fn invalid_credentials_prevent_launch_and_a_failed_start_can_be_retried() -> Result<()> {
    use serde_json::json;
    let temp = TempDir::new()?;
    let root = temp.path();
    profile(root)?;
    let config = root.join("config/kirika");
    let token = config.join("token");
    let log = root.join("state/kirika/service.log");
    fs::write(&token, "invalid")?;
    fs::write(config.join("config.toml"), "invalid TOML =")?;
    let port = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
        .local_addr()?
        .port()
        .to_string();
    let mut adapter = mcp::Adapter::launch(
        configured(root).args(["mcp", "--port", &port]),
        "2025-11-25",
    )
    .await?;
    let error = adapter.call("list_voices", json!({}), true).await?;
    assert_eq!(error["error"], "credential_unavailable");
    assert!(!log.exists());
    fs::remove_file(token)?;
    let failure = adapter.call("list_voices", json!({}), true).await?;
    assert_eq!(failure["error"], "service_start_failed");
    assert!(fs::read_to_string(&log)?.contains("read Kirika config"));
    profile(root)?;
    adapter.call("list_voices", json!({}), false).await?;
    ensure!(configured(root).arg("shutdown").status().await?.success());
    adapter.close().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "binds Unix and loopback sockets"]
async fn qwen_reuses_imported_voices_and_limits_custom_voice_to_its_speaker() -> Result<()> {
    let tmp = TempDir::new()?;
    let root = tmp.path();
    profile(root)?;
    let voices = root.join("data/kirika/voices");
    fs::create_dir(voices.join("second"))?;
    for file in ["reference.wav", "reference.txt"] {
        fs::copy(
            voices.join("test").join(file),
            voices.join("second").join(file),
        )?;
    }
    fs::create_dir_all(voices.join("test/emotions/happy"))?;
    for file in ["reference.wav", "reference.txt"] {
        fs::copy(
            voices.join("test").join(file),
            voices.join("test/emotions/happy").join(file),
        )?;
    }
    let model = root.join("base.gguf");
    qwen_model(&model, br#"{"tts_model_type":"base"}"#)?;
    let config = root.join("config/kirika/config.toml");
    let original = fs::read(&config)?;
    let configure = |voice: &str| {
        let mut cmd = configured(root);
        cmd.args([
            "setup",
            "headless",
            "--configure-only",
            "--backend",
            "cpu",
            "--voice",
            voice,
            "--languages",
            "en,ja",
            "--model",
        ])
        .arg(&model);
        cmd
    };
    ensure!(!configure("missing").status().await?.success());
    ensure!(!voices.join("missing").exists() && fs::read(&config)? == original);
    ensure!(configure("test").status().await?.success());
    ensure!(
        configured(root)
            .args(["voices", "default", "second"])
            .status()
            .await?
            .success()
    );
    let (server, port) = start(root, &[]).await?;
    wait_ready(root, &port).await?;
    let catalog = cli(root, &port, &["voices", "list", "--json"]).await?;
    ensure!(
        catalog["default_voice"] == "second"
            && catalog["voices"] == serde_json::json!(["second", "test"])
    );
    let mut adapter = mcp::Adapter::launch(
        configured(root).args(["mcp", "--no-start", "--port", &port]),
        "2025-11-25",
    )
    .await?;
    let default = adapter
        .call("voice_capabilities", serde_json::json!({}), false)
        .await?;
    assert_eq!(default["voice"], "second");
    assert_eq!(default["emotion"]["supported"], serde_json::json!([]));
    let named = adapter
        .call(
            "voice_capabilities",
            serde_json::json!({"voice":"test"}),
            false,
        )
        .await?;
    assert_eq!(
        named["emotion"]["supported"],
        serde_json::json!(["elation", "amusement", "enthusiasm"])
    );
    adapter.close().await?;
    for (name, emotion, ok) in [
        ("test", "elation", true),
        ("second", "elation", false),
        ("test", "anger", false),
        ("test", "relief", false),
    ] {
        let result = configured(root)
            .args([
                "speak",
                "--http",
                "--port",
                &port,
                "--voice",
                name,
                "--emotion",
                emotion,
                "--output",
            ])
            .arg(root.join(format!("{name}-{emotion}.wav")))
            .arg("Expressive request.")
            .output()
            .await?;
        ensure!(
            result.status.success() == ok,
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    for (code, ok) in [("ja-JP", true), ("uk", false)] {
        let result = configured(root)
            .args([
                "speak",
                "--http",
                "--port",
                &port,
                "--voice",
                "test",
                "--language",
                code,
                "--output",
            ])
            .arg(root.join(format!("{code}.wav")))
            .arg("完了です。")
            .output()
            .await?;
        ensure!(
            result.status.success() == ok,
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    stop(server).await?;
    let log = fs::read_to_string(root.join("requests.jsonl"))?;
    let line = log
        .lines()
        .find(|s| s.contains("完了です。"))
        .context("missing Qwen request")?;
    let request: Value = serde_json::from_str(line)?;
    ensure!(
        request["model"] == "qwen3-tts"
            && request["options"]["language"] == "ja"
            && request["voice"] == "test"
    );
    ensure!(!line.contains("voice_ref") && log.matches("完了です。").count() == 1);

    let expressive: Vec<Value> = log
        .lines()
        .filter(|line| line.contains("Expressive request."))
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    ensure!(
        expressive.len() == 1
            && expressive[0]["input"] == "Expressive request."
            && expressive[0]["voice"] == "test:happy"
    );
    let custom = root.join("trained.gguf");
    single_speaker(&custom, "sakura")?;
    ensure!(
        configured(root)
            .args(["setup", "headless", "--configure-only", "--model"])
            .arg(custom)
            .args(["--speaker", "Sakura"])
            .status()
            .await?
            .success()
    );
    let (server, port) = start(root, &[]).await?;
    wait_ready(root, &port).await?;
    let catalog = cli(root, &port, &["voices", "list"]).await?;
    ensure!(catalog["voices"] == serde_json::json!(["Sakura"]));
    stop(server).await?;
    ensure!(voices.join("test/reference.wav").exists());
    Ok(())
}

#[tokio::test]
#[ignore = "binds a Unix socket"]
async fn seeded_higgs_creation_preserves_the_qwen_default() -> Result<()> {
    let tmp = TempDir::new()?;
    let root = tmp.path();
    profile(root)?;
    let custom = root.join("custom.gguf");
    custom_model(&custom)?;
    let higgs = root.join("model.gguf");
    model_file(&higgs, "higgs_audio_tts")?;
    local_command(
        root,
        &[
            "setup",
            "local",
            "--configure-only",
            "--model",
            custom.to_str().unwrap(),
            "--speaker",
            "Vivian",
            "--speaker-instructions",
        ],
    )
    .await?;
    local_command(
        root,
        &[
            "models",
            "add",
            "generator",
            "--model",
            higgs.to_str().unwrap(),
            "--prefix",
            "h-",
        ],
    )
    .await?;
    let config = root.join("config/kirika/config.toml");
    let saved = fs::read(&config)?;
    local_command(
        root,
        &[
            "setup",
            "local",
            "--configure-only",
            "--model",
            custom.to_str().unwrap(),
        ],
    )
    .await?;
    assert_eq!(fs::read(&config)?, saved);
    let voices = root.join("data/kirika/voices");
    let create = |name: &str| {
        let mut cmd = configured(root);
        cmd.args([
            "voices",
            "create",
            name,
            "--designer",
            "higgs",
            "--seed",
            "77",
        ]);
        cmd
    };
    let invalid = create("invalid")
        .args(["--description", "ignored"])
        .output()
        .await?;
    assert!(!invalid.status.success() && !voices.join("invalid").exists());
    let conflict = create("invalid")
        .arg("--higgs-model")
        .arg(&higgs)
        .arg("--model")
        .arg(&custom)
        .output()
        .await?;
    assert!(!conflict.status.success() && !voices.join("invalid").exists());
    let first = create("plain").output().await?;
    ensure!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let result: Value = serde_json::from_slice(&first.stdout)?;
    assert_eq!(result["variants"], serde_json::json!([]));
    let base = voices.join("plain");
    assert!(!base.join("emotions").exists());
    let metadata: toml::Value = toml::from_str(&fs::read_to_string(base.join("voice.toml"))?)?;
    assert_eq!(metadata["origin"]["generator"].as_str(), Some("higgs"));
    assert_eq!(metadata["origin"]["seed"].as_integer(), Some(77));
    let log = fs::read_to_string(root.join("requests.jsonl"))?;
    let request: Value = serde_json::from_str(log.lines().last().unwrap())?;
    assert_eq!(request["model"], "higgs");
    assert_eq!(request["options"]["seed"], 77);
    assert!(request.get("voice").is_none() && request["options"].get("instruct").is_none());
    assert_eq!(
        request["input"],
        fs::read_to_string(base.join("reference.txt"))?.trim()
    );
    let wav = fs::read(base.join("reference.wav"))?;
    assert!(!create("plain").output().await?.status.success());
    assert_eq!(fs::read(base.join("reference.wav"))?, wav);

    let all = || {
        let mut cmd = create("expressive");
        cmd.env("MOCK_REFERENCE", "1")
            .args(["--emotions", "all", "--model"])
            .arg(&higgs);
        cmd
    };
    let failure = all().env("MOCK_SHORT_ANGER", "1").output().await?;
    assert!(!failure.status.success() && !voices.join("expressive").exists());
    let success = all().output().await?;
    ensure!(
        success.status.success(),
        "{}",
        String::from_utf8_lossy(&success.stderr)
    );
    let result: Value = serde_json::from_slice(&success.stdout)?;
    assert_eq!(result["variants"].as_array().unwrap().len(), 6);
    let status: Value = serde_json::from_slice(
        &local_command(root, &["voices", "inspect", "expressive", "--json"]).await?,
    )?;
    assert_eq!(status["status"], "complete");
    assert_eq!(fs::read(config)?, saved);
    let list: Value =
        serde_json::from_slice(&local_command(root, &["voices", "list", "--local"]).await?)?;
    assert_eq!(list["default_voice"], "Vivian");
    assert_eq!(list["details"]["h-expressive"]["model"], "generator");
    Ok(())
}

#[tokio::test]
#[ignore = "binds a Unix socket"]
async fn voice_design_retries_only_the_limited_expression() -> Result<()> {
    let tmp = TempDir::new()?;
    let root = tmp.path();
    profile(root)?;
    let model = root.join("design.gguf");
    qwen_model(
        &model,
        br#"{"tts_model_type":"voice_design","tts_model_size":"1b7"}"#,
    )?;
    let output = configured(root)
        .env("MOCK_REFERENCE", "1")
        .env("MOCK_FEAR_ERROR", "limit_42")
        .args([
            "voices",
            "create",
            "akemi",
            "--language",
            "ja",
            "--seed",
            "42",
        ])
        .args(["--emotions", "all", "--description", "A warm narrator"])
        .args(["--backend", "cpu", "--model"])
        .arg(model)
        .output()
        .await?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure!(output.status.success(), "{stderr}");
    let result: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(result["variants"].as_array().unwrap().len(), 6);
    let log = fs::read_to_string(root.join("requests.jsonl"))?;
    assert_eq!(log.lines().count(), 8);
    let mut fear_seeds = Vec::new();
    for line in log.lines() {
        let request: Value = serde_json::from_str(line)?;
        let seed = request["options"]["seed"]
            .as_u64()
            .context("missing seed")?;
        if request["input"]
            .as_str()
            .unwrap()
            .starts_with("<|emotion:fear|>")
        {
            fear_seeds.push(seed);
        } else {
            assert_eq!(seed, 42);
        }
    }
    assert_eq!(fear_seeds, [42, 43]);
    let dir = root.join("data/kirika/voices/akemi");
    let wav = hound::WavReader::open(dir.join("emotions/fearful/reference.wav"))?;
    assert_eq!(wav.duration(), 24_000);
    for (file, seed) in [("voice.toml", 42), ("emotions/fearful/voice.toml", 43)] {
        let metadata: toml::Value = toml::from_str(&fs::read_to_string(dir.join(file))?)?;
        assert_eq!(metadata["origin"]["seed"].as_integer(), Some(seed));
    }
    Ok(())
}

#[tokio::test]
#[ignore = "binds a Unix socket"]
async fn expression_retries_are_bounded_and_preserve_the_library() -> Result<()> {
    for (mode, diagnostic, expected) in [
        ("limit", "generation_limit", 3),
        ("reject", "worker_rejected", 1),
    ] {
        let tmp = TempDir::new()?;
        let root = tmp.path();
        profile(root)?;
        let output = configured(root)
            .env("MOCK_REFERENCE", "1")
            .env("MOCK_FEAR_ERROR", mode)
            .args(["voices", "enrich", "test", "--emotions", "happy,fearful"])
            .output()
            .await?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        ensure!(
            !output.status.success() && stderr.contains(diagnostic),
            "{stderr}"
        );
        if mode == "limit" {
            ensure!(stderr.contains("fearful reference at seed 44"), "{stderr}");
            ensure!(!stderr.contains("GPU speech worker failed"), "{stderr}");
        }
        let log = fs::read_to_string(root.join("requests.jsonl"))?;
        assert_eq!(log.lines().count(), 1 + expected);
        assert!(!root.join("data/kirika/voices/test/emotions").exists());
    }
    Ok(())
}

#[tokio::test]
#[ignore = "binds a Unix socket"]
async fn design_enrich_and_clone_share_private_references() -> Result<()> {
    let tmp = TempDir::new()?;
    let root = tmp.path();
    profile(root)?;
    let config = root.join("config/kirika/config.toml");
    let original = fs::read(&config)?;
    let model = root.join("design.gguf");
    qwen_model(
        &model,
        br#"{"tts_model_type":"voice_design","tts_model_size":"1b7"}"#,
    )?;
    let voice = root.join("data/kirika/voices/designed");
    let create = || {
        let mut cmd = configured(root);
        cmd.args([
            "voices",
            "create",
            "designed",
            "--description",
            "A quiet narrator",
            "--language",
            "ja",
            "--seed",
            "12",
            "--model",
        ])
        .arg(&model);
        cmd
    };
    ensure!(!create().status().await?.success());
    ensure!(!voice.exists());
    ensure!(
        create()
            .args(["--emotions", "available"])
            .status()
            .await?
            .success()
    );
    ensure!(!create().status().await?.success());
    let base = fs::read(voice.join("reference.wav"))?;
    let enrich = || {
        let mut cmd = configured(root);
        cmd.env("MOCK_REFERENCE", "1")
            .args(["voices", "enrich", "designed"]);
        cmd
    };
    // The mock produces a short invalid second clip. Neither may be published.
    ensure!(
        !enrich()
            .env("MOCK_SHORT_ANGER", "1")
            .status()
            .await?
            .success()
    );
    ensure!(!voice.join("emotions").exists());
    ensure!(
        enrich()
            .args(["--emotions", "happy"])
            .status()
            .await?
            .success()
    );
    let pair = voice.join("emotions/happy");
    let transcript = fs::read_to_string(pair.join("reference.txt"))?;
    ensure!(!transcript.contains("<|") && transcript.contains("嬉しい"));
    ensure!(
        enrich()
            .args(["--emotions", "happy"])
            .status()
            .await?
            .success()
    );
    ensure!(fs::read(&config)? == original && fs::read(voice.join("reference.wav"))? == base);
    let inspect = configured(root)
        .args(["voices", "inspect", "designed", "--json"])
        .output()
        .await?;
    let info: Value = serde_json::from_slice(&inspect.stdout)?;
    ensure!(info["status"] == "partial" && info["missing_emotions"].as_array().unwrap().len() == 5);
    ensure!(info["references"]["base"]["reference"]["provenance"]["origin"]["kind"] == "design");
    ensure!(
        info["references"]["happy"]["reference"]["provenance"]["origin"]["kind"] == "generated"
    );
    let log = fs::read_to_string(root.join("requests.jsonl"))?;
    let first: Value = serde_json::from_str(log.lines().next().unwrap())?;
    ensure!(
        first["options"]["instruct"] == "A quiet narrator"
            && first["options"]["language"] == "ja"
            && first["options"]["seed"] == 12
    );
    ensure!(first.get("voice").is_none());
    let completed = enrich()
        .args(["--missing-emotions", "--generator", "higgs"])
        .output()
        .await?;
    ensure!(
        completed.status.success(),
        "{}",
        String::from_utf8_lossy(&completed.stderr)
    );
    let report: Value = serde_json::from_slice(&completed.stdout)?;
    ensure!(
        report["generated"].as_array().unwrap().len() == 5
            && report["missing_emotions"] == serde_json::json!([])
    );
    ensure!(fs::read_to_string(pair.join("reference.txt"))? == transcript);
    ensure!(fs::read(&config)? == original);

    let base_model = root.join("base.gguf");
    qwen_model(&base_model, br#"{"tts_model_type":"base"}"#)?;
    // Keep the active worker fixed while switching the reference preset.
    fs::write(
        &config,
        format!(
            "model_family = \"qwen3-tts\"\nengine = {:?}\nmodel = {:?}\nbackend = \"cpu\"\nvoice_dir = {:?}\n",
            root.join("audiocpp_server"),
            base_model,
            voice
        ),
    )?;
    let speak = || {
        let mut cmd = configured(root);
        cmd.args(["speak", "--emotion", "enthusiasm", "--output"])
            .arg(root.join("spoken.wav"))
            .arg("Tests passed.");
        cmd
    };
    ensure!(speak().status().await?.success());
    let last = || -> Result<Value> {
        Ok(serde_json::from_str(
            fs::read_to_string(root.join("requests.jsonl"))?
                .lines()
                .last()
                .unwrap(),
        )?)
    };
    let body = last()?;
    ensure!(body["voice"] == "designed:happy" && body["input"] == "Tests passed.");
    ensure!(body["options"].get("instruct").is_none());
    single_speaker(&base_model, "sakura")?;
    let config_text = fs::read_to_string(&config)?;
    fs::write(&config, format!("{config_text}qwen_speaker = \"Sakura\"\n"))?;
    let packaged = || {
        let mut cmd = configured(root);
        cmd.args(["speak", "--emotion", "anger", "--output"])
            .arg(root.join("angry.wav"))
            .arg("Again.");
        cmd
    };
    ensure!(!packaged().status().await?.success());
    fs::write(
        &config,
        format!("{config_text}qwen_speaker = \"Sakura\"\nspeaker_instructions = true\n"),
    )?;
    ensure!(packaged().status().await?.success());
    let body = last()?;
    ensure!(
        body["options"]["instruct"] == "Speak with anger."
            && body["input"] == "Again."
            && body["voice"] == "sakura"
    );
    // Packaged speech no longer uses the reference directory. The designer
    // can reuse its name immediately, including after a complete enrichment.
    let deleted = configured(root)
        .args(["voices", "delete", "designed", "--yes"])
        .output()
        .await?;
    ensure!(
        deleted.status.success(),
        "{}",
        String::from_utf8_lossy(&deleted.stderr)
    );
    ensure!(!voice.exists());
    ensure!(
        create()
            .args(["--emotions", "available"])
            .status()
            .await?
            .success()
    );
    ensure!(voice.join("reference.wav").is_file() && !voice.join("emotions").exists());
    Ok(())
}

fn custom_model(path: &Path) -> Result<()> {
    qwen_model(path, br#"{"tts_model_type":"custom_voice","tts_model_size":"1b7","talker_config":{"spk_id":{"vivian":1,"serena":2}}}"#)
}

fn single_speaker(path: &Path, speaker: &str) -> Result<()> {
    let config = serde_json::json!({"tts_model_type":"custom_voice","tts_model_size":"1b7","talker_config":{"spk_id":{(speaker):1}}});
    qwen_model(path, &serde_json::to_vec(&config)?)
}

fn qwen_model(path: &Path, config: &[u8]) -> Result<()> {
    let mut data = gguf::tagged("qwen3_tts");
    let mut array = |name: &str, kind: u32, count: u64, payload: &[u8]| {
        let key = format!("audiocpp.embedded_files.{name}");
        data.extend((key.len() as u64).to_le_bytes());
        data.extend(key.as_bytes());
        data.extend(9u32.to_le_bytes());
        data.extend(kind.to_le_bytes());
        data.extend(count.to_le_bytes());
        data.extend(payload);
    };
    let size = config.len() as u64;
    array(
        "names",
        8,
        1,
        &[11u64.to_le_bytes().as_slice(), b"config.json"].concat(),
    );
    array(
        "offsets",
        10,
        2,
        &[0u64.to_le_bytes(), size.to_le_bytes()].concat(),
    );
    array("data", 0, size, config);
    fs::write(path, data)?;
    Ok(())
}

async fn local_command(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = configured(root).args(args).output().await?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(out.stdout)
}

#[tokio::test]
async fn deleting_the_last_reference_preserves_the_builtin_default() -> Result<()> {
    let tmp = TempDir::new()?;
    let root = tmp.path();
    profile(root)?;
    let voices = root.join("data/kirika/voices");
    let mamiko = voices.join("mamiko");
    fs::rename(voices.join("test"), &mamiko)?;
    let wav = fs::read(mamiko.join("reference.wav"))?;
    let custom = root.join("custom.gguf");
    custom_model(&custom)?;
    let config = root.join("config/kirika/config.toml");
    qwen_model(&root.join("model.gguf"), br#"{"tts_model_type":"base"}"#)?;
    let settings = format!(
        "model_family='qwen3-tts'\nmodel={:?}\nvoice_dir={mamiko:?}\n\
         default_voice='aiden'\n[[models]]\nid='custom'\nfamily='qwen3-tts'\n\
         path={custom:?}\naliases={{serena='aiden'}}\n",
        root.join("model.gguf")
    );
    fs::write(&config, &settings)?;
    for option in ["--dry-run", "--yes"] {
        local_command(root, &["voices", "delete", "mamiko", option]).await?;
        assert_eq!(mamiko.exists(), option == "--dry-run");
        assert_eq!(fs::read_to_string(&config)?, settings);
    }
    let list = ["voices", "list", "--local"];
    let catalog: Value = serde_json::from_slice(&local_command(root, &list).await?)?;
    assert_eq!(catalog["default_voice"], "aiden");
    assert_eq!(catalog["voices"], serde_json::json!(["aiden", "vivian"]));

    let other = voices.join("other");
    fs::create_dir(&other)?;
    fs::write(other.join("reference.wav"), wav)?;
    fs::write(other.join("reference.txt"), "Another voice.")?;
    fs::write(
        &config,
        settings.replace("default_voice='aiden'", "default_voice='other'"),
    )?;
    let catalog: Value = serde_json::from_slice(&local_command(root, &list).await?)?;
    assert_eq!(catalog["default_voice"], "other");
    assert_eq!(catalog["details"]["other"]["source"], "reference");
    let blocked = configured(root)
        .args(["voices", "delete", "other", "--yes"])
        .output()
        .await?;
    assert!(!blocked.status.success());
    assert!(String::from_utf8(blocked.stderr)?.contains("default voice"));
    assert!(other.join("reference.wav").exists());
    Ok(())
}

#[tokio::test]
async fn a_registered_reference_and_its_alias_remain_protected() -> Result<()> {
    let tmp = TempDir::new()?;
    let root = tmp.path();
    profile(root)?;
    let config = root.join("config/kirika/config.toml");
    let original = fs::read_to_string(&config)?;
    let base = root.join("base.gguf");
    qwen_model(&base, br#"{"tts_model_type":"base"}"#)?;
    let custom = root.join("custom.gguf");
    custom_model(&custom)?;
    for (binding, reason) in [
        ("voice='test'", "registered model base"),
        ("aliases={test='reader'}", "alias reader"),
    ] {
        fs::write(
            &config,
            format!(
                "{original}default_voice='vivian'\n[[models]]\nid='custom'\nfamily='qwen3-tts'\npath={custom:?}\n\
             [[models]]\nid='base'\nfamily='qwen3-tts'\npath={base:?}\nprefix='base-'\n{binding}\n"
            ),
        )?;
        let blocked = configured(root)
            .args(["voices", "delete", "test", "--yes"])
            .output()
            .await?;
        assert!(!blocked.status.success());
        assert!(String::from_utf8(blocked.stderr)?.contains(reason));
        assert!(root.join("data/kirika/voices/test/reference.wav").is_file());
    }
    Ok(())
}

#[tokio::test]
#[ignore = "binds a Unix socket"]
async fn reconfiguring_after_a_default_switch_does_not_recreate_the_deleted_voice() -> Result<()> {
    let tmp = TempDir::new()?;
    let root = tmp.path();
    profile(root)?;
    let custom = root.join("custom.gguf");
    custom_model(&custom)?;
    local_command(
        root,
        &[
            "models",
            "add",
            "qwen3-tts",
            "--model",
            custom.to_str().unwrap(),
        ],
    )
    .await?;
    local_command(root, &["voices", "default", "serena"]).await?;
    local_command(root, &["voices", "delete", "test", "--yes"]).await?;
    local_command(root, &["setup", "headless", "--configure-only"]).await?;
    assert!(!root.join("data/kirika/voices/test").exists());
    let models: Value = serde_json::from_slice(&local_command(root, &["models", "list"]).await?)?;
    assert_eq!(models[0]["voices"], serde_json::json!([]));
    assert_eq!(models[1]["default"], true);
    let log = fs::read_to_string(root.join("requests.jsonl"))?;
    let last: Value = serde_json::from_str(log.lines().last().unwrap())?;
    assert_eq!(last["model"], "qwen3-tts");
    Ok(())
}

#[tokio::test]
#[ignore = "binds Unix and loopback sockets"]
async fn routes_builtin_reference_and_trained_voices_in_one_service() -> Result<()> {
    use serde_json::json;

    let tmp = TempDir::new()?;
    let root = tmp.path();
    profile(root)?;
    let voice = root.join("data/kirika/voices/test");
    let angry = voice.join("emotions/angry");
    fs::create_dir_all(&angry)?;
    for file in ["reference.wav", "reference.txt"] {
        fs::copy(voice.join(file), angry.join(file))?;
    }
    let custom = root.join("custom.gguf");
    custom_model(&custom)?;
    let trained = root.join("trained.gguf");
    single_speaker(&trained, "test")?;
    let kokoro = root.join("kokoro.gguf");
    model_file(&kokoro, "kokoro_tts")?;
    let base = root.join("base.gguf");
    qwen_model(&base, br#"{"tts_model_type":"base"}"#)?;
    let add = |id: &str, path: &Path, args: &[&str]| {
        let mut cmd = configured(root);
        cmd.args(["models", "add", id, "--model"])
            .arg(path)
            .args(args);
        cmd
    };
    ensure!(
        add("custom", &custom, &["--speaker-instructions"])
            .status()
            .await?
            .success()
    );
    let config = root.join("config/kirika/config.toml");
    let before = fs::read(&config)?;
    ensure!(
        !add("trained", &trained, &["--speaker", "test", "--trained"])
            .status()
            .await?
            .success()
    );
    ensure!(fs::read(&config)? == before);
    ensure!(
        add(
            "trained",
            &trained,
            &["--speaker", "test", "--trained", "--alias", "test=mamiko"]
        )
        .status()
        .await?
        .success()
    );
    ensure!(
        add("compact", &kokoro, &["--prefix", "ko-"])
            .status()
            .await?
            .success()
    );
    ensure!(
        add("base", &base, &["--prefix", "ref-", "--voice", "test"])
            .status()
            .await?
            .success()
    );
    ensure!(
        configured(root)
            .args(["voices", "default", "serena"])
            .status()
            .await?
            .success()
    );
    ensure!(
        !configured(root)
            .args(["models", "remove", "custom"])
            .status()
            .await?
            .success()
    );
    fs::write(
        root.join("config/kirika/notifications.toml"),
        "[profiles.success]\nvoice='vivian'\n[profiles.build_failed]\nvoice='ref-test'\nemotion='anger'\n",
    )?;
    let (server, port) = start(root, &[]).await?;
    wait_ready(root, &port).await?;
    let catalog = cli(root, &port, &["voices", "list"]).await?;
    let local = configured(root)
        .args(["voices", "list", "--json"])
        .output()
        .await?;
    assert!(local.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&local.stdout)?, catalog);
    ensure!(
        catalog["default_voice"] == "serena" && catalog["details"]["mamiko"]["source"] == "trained"
    );
    ensure!(
        catalog["details"]["vivian"]["model"] == "custom"
            && catalog["languages"]["ko-af_heart"] == "en-us"
    );
    ensure!(
        !catalog.to_string().contains(root.to_str().unwrap())
            && !catalog.to_string().contains("synthetic test voice")
    );
    let mut adapter = mcp::Adapter::launch(
        configured(root).args(["mcp", "--no-start", "--port", &port]),
        "2025-11-25",
    )
    .await?;
    for (args, name, model, method, count) in [
        (json!({}), "serena", "custom", Some("instruction"), 21),
        (json!({"voice":"mamiko"}), "mamiko", "trained", None, 0),
        (
            json!({"voice":"ko-af_heart"}),
            "ko-af_heart",
            "compact",
            None,
            0,
        ),
        (json!({"voice":"test"}), "test", "higgs", Some("tag"), 21),
    ] {
        let info = adapter.call("voice_capabilities", args, false).await?;
        assert_eq!(info["voice"], name);
        assert_eq!(info["model"], model);
        assert_eq!(info["emotion"]["method"], json!(method));
        assert_eq!(
            info["emotion"]["supported"].as_array().unwrap().len(),
            count
        );
        assert_eq!(info["sfx"].as_array().unwrap().is_empty(), model != "higgs");
    }
    let info = adapter
        .call(
            "voice_capabilities",
            json!({"profile":"build_failed"}),
            false,
        )
        .await?;
    assert_eq!(info["voice"], "ref-test");
    assert_eq!(info["model"], "base");
    assert_eq!(
        info["emotion"],
        json!({"supported":["anger"], "method":"reference"})
    );
    assert_eq!(info["profile"]["compatible"], true);
    assert!(!info.to_string().contains("test:angry"));
    assert!(!info.to_string().contains(root.to_str().unwrap()));
    let incompatible = adapter
        .call(
            "voice_capabilities",
            json!({"profile":"build_failed","voice":"mamiko"}),
            false,
        )
        .await?;
    assert_eq!(incompatible["profile"]["compatible"], false);
    assert_eq!(incompatible["profile"]["emotion"], "anger");
    adapter.close().await?;
    let listing = configured(root)
        .args(["voices", "list", "--port", &port, "--plain"])
        .output()
        .await?;
    ensure!(listing.status.success());
    let text = String::from_utf8(listing.stdout)?;
    assert!(text.contains("Qwen3-TTS · custom · built-in\n  serena ★  vivian"));
    assert!(text.contains("Qwen3-TTS · trained · trained\n  mamiko"));
    assert!(text.contains("Qwen3-TTS · base · reference\n  ref-test"));
    assert_eq!(text.matches("Kokoro · compact · built-in").count(), 1);
    assert!(text.contains("English (US)") && text.contains("ko-af_heart"));
    assert!(text.ends_with("· 5 models\n") || text.contains("· 5 models ·"));
    assert!(!text.contains(root.to_str().unwrap()));
    for (i, (options, model, voice)) in [
        (
            vec!["--profile", "success", "--emotion", "anger"],
            "custom",
            Some("vivian"),
        ),
        (
            vec!["--voice", "mamiko", "--profile", "success"],
            "trained",
            Some("test"),
        ),
        (vec!["--voice", "ko-af_heart"], "compact", Some("af_heart")),
        (vec!["--voice", "ref-test"], "base", Some("test")),
        (
            vec!["--profile", "build_failed"],
            "base",
            Some("test:angry"),
        ),
        (vec!["--voice", "test"], "higgs", Some("test")),
        (vec![], "custom", Some("serena")),
    ]
    .into_iter()
    .enumerate()
    {
        let text = format!("Route number {i}.");
        let output = configured(root)
            .args(["notify", "--port", &port])
            .args(options)
            .arg("--output")
            .arg(root.join(format!("{i}.wav")))
            .arg(&text)
            .output()
            .await?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let log = fs::read_to_string(root.join("requests.jsonl"))?;
        let req: Value = serde_json::from_str(
            log.lines()
                .find(|s| s.contains(&text))
                .context("missing speech")?,
        )?;
        ensure!(
            req["model"] == model && req["voice"].as_str() == voice,
            "{req}"
        );
        if i == 0 {
            ensure!(req["options"]["instruct"] == "Speak with anger.");
        }
    }
    ensure!(
        !configured(root)
            .args([
                "notify",
                "--port",
                &port,
                "--voice",
                "mamiko",
                "--emotion",
                "anger",
                "Reject this."
            ])
            .output()
            .await?
            .status
            .success()
    );
    stop(server).await?;
    ensure!(
        configured(root)
            .args(["speak", "--voice", "vivian", "--output"])
            .arg(root.join("standalone.wav"))
            .arg("Standalone.")
            .status()
            .await?
            .success()
    );
    ensure!(
        configured(root)
            .args(["models", "remove", "trained"])
            .status()
            .await?
            .success()
    );
    ensure!(trained.is_file());
    Ok(())
}

#[tokio::test]
async fn voice_listing_works_offline_and_respects_connection_settings() -> Result<()> {
    let tmp = TempDir::new()?;
    let root = tmp.path();
    profile(root)?;
    let list = || {
        let mut cmd = configured(root);
        cmd.args(["voices", "list"]);
        cmd
    };
    let offline = list().output().await?;
    ensure!(
        offline.status.success(),
        "{}",
        String::from_utf8_lossy(&offline.stderr)
    );
    let catalog: Value = serde_json::from_slice(&offline.stdout)?;
    assert_eq!(catalog["default_voice"], "test");
    assert!(catalog.get("details").is_none());
    assert!(!root.join("config/kirika/worker.lock").exists());
    for args in [
        &["--remote"][..],
        &["--port", "9000"],
        &["--token-file", "/missing"],
    ] {
        assert!(!list().args(args).output().await?.status.success());
    }
    fs::write(
        root.join("config/kirika/client.json"),
        r#"{"server":"localhost:9000"}"#,
    )?;
    assert!(!list().output().await?.status.success());
    let local = list()
        .args(["--local", "--plain"])
        .env("KIRIKA_SERVER", "invalid url")
        .output()
        .await?;
    assert!(local.status.success());
    assert!(String::from_utf8(local.stdout)?.contains("test ★"));
    Ok(())
}

#[tokio::test]
async fn local_catalog_discovers_embedded_speakers_and_rejects_damaged_metadata() -> Result<()> {
    let tmp = TempDir::new()?;
    let root = tmp.path();
    profile(root)?;
    let custom = root.join("custom.gguf");
    custom_model(&custom)?;
    let add = || {
        let mut cmd = configured(root);
        cmd.args(["models", "add", "custom", "--model"])
            .arg(&custom);
        cmd
    };
    let config = root.join("config/kirika/config.toml");
    let before = fs::read(&config)?;
    let original = fs::read(&custom)?;
    fs::write(&custom, &original[..original.len() - 1])?;
    ensure!(!add().output().await?.status.success());
    fs::write(&custom, original)?;
    for args in [
        ["--speaker", "unknown"],
        ["--alias", "vivian=serena"],
        ["--alias", "missing=speaker"],
        ["--alias", "serena=../file"],
    ] {
        ensure!(!add().args(args).output().await?.status.success());
        ensure!(fs::read(&config)? == before);
    }
    ensure!(
        add()
            .args(["--speaker", "Vivian", "--alias", "serena=reader"])
            .output()
            .await?
            .status
            .success()
    );
    let result = configured(root)
        .args(["models", "inspect", "custom"])
        .output()
        .await?;
    ensure!(result.status.success());
    let item: Value = serde_json::from_slice(&result.stdout)?;
    ensure!(item["voices"] == serde_json::json!(["Vivian", "reader"]));
    let list = configured(root).args(["models", "list"]).output().await?;
    let catalog: Value = serde_json::from_slice(&list.stdout)?;
    assert_eq!(catalog[1], item);
    assert_eq!(String::from_utf8(list.stdout)?, format!("{catalog}\n"));
    let pretty = configured(root)
        .args(["models", "list", "--json"])
        .output()
        .await?;
    assert_eq!(String::from_utf8(pretty.stdout)?, format!("{catalog:#}\n"));
    let plain = configured(root)
        .args(["models", "list", "--plain"])
        .output()
        .await?;
    let table = String::from_utf8(plain.stdout)?;
    assert!(table.starts_with("MODEL") && table.contains("DEFAULT"));
    assert_eq!(table.matches('✓').count(), 1);
    assert!(table.contains("custom") && table.contains("Qwen3-TTS"));
    assert!(table.ends_with("2 models · 3 voices\n"), "{table}");
    let inspect = configured(root)
        .args(["models", "inspect", "custom", "--plain"])
        .output()
        .await?;
    assert!(String::from_utf8(inspect.stdout)?.contains("Vivian  reader"));
    let details = configured(root)
        .args(["voices", "inspect", "reader", "--json"])
        .output()
        .await?;
    ensure!(details.status.success());
    let info: Value = serde_json::from_slice(&details.stdout)?;
    ensure!(info["speaker"] == "serena" && info["voice"] == "reader");
    assert_eq!(String::from_utf8(details.stdout)?, format!("{info:#}\n"));
    let compact = configured(root)
        .args(["voices", "inspect", "reader"])
        .output()
        .await?;
    assert_eq!(String::from_utf8(compact.stdout)?, format!("{info}\n"));
    let text = configured(root)
        .args(["voices", "inspect", "reader", "--plain"])
        .output()
        .await?;
    assert!(String::from_utf8(text.stdout)?.contains("reader (custom / serena)"));
    Ok(())
}
