//! Run with a private profile, a real GPU and isolated PipeWire ports.
use super::*;
use std::{
    collections::BTreeMap,
    env, fs,
    os::unix::fs::{DirBuilderExt, MetadataExt},
};

fn local(root: &Path) -> Command {
    let mut cmd = kirika(root);
    cmd.env("XDG_RUNTIME_DIR", root.join("runtime")).env(
        "PIPEWIRE_RUNTIME_DIR",
        env::var_os("PIPEWIRE_RUNTIME_DIR")
            .or_else(|| env::var_os("XDG_RUNTIME_DIR"))
            .expect("desktop session"),
    );
    cmd
}

async fn create_test_voice(root: &Path, seed: &str) -> Result<()> {
    let status = local(root)
        .args([
            "voices",
            "create",
            "test",
            "--designer",
            "higgs",
            "--seed",
            seed,
            "--backend",
            "auto",
        ])
        .status()
        .await?;
    ensure!(status.success(), "voice generation failed");
    Ok(())
}

async fn configure(root: &Path) -> Result<()> {
    let status = local(root)
        .args([
            "setup",
            "local",
            "--configure-only",
            "--voice",
            "test",
            "--backend",
            "auto",
        ])
        .status()
        .await?;
    ensure!(status.success(), "voice configuration failed");
    Ok(())
}

async fn refuses(root: &Path, args: &[&str], reason: &str) -> Result<()> {
    let output = timeout(Duration::from_secs(15), local(root).args(args).output()).await??;
    let message = String::from_utf8_lossy(&output.stderr);
    ensure!(
        !output.status.success() && message.contains(reason),
        "{args:?}: {message}"
    );
    Ok(())
}

// Check file identity as well as audio so redundant rewrites cannot pass.
#[derive(PartialEq)]
struct CachedClip {
    inode: u64,
    modified: std::time::SystemTime,
    wav: Vec<u8>,
}

fn cache(root: &Path) -> Result<BTreeMap<PathBuf, CachedClip>> {
    let mut clips = BTreeMap::new();
    for dir in fs::read_dir(root.join("cache/kirika/errors"))? {
        for file in fs::read_dir(dir?.path())? {
            let path = file?.path();
            let meta = path.metadata()?;
            ensure!(meta.mode() & 0o077 == 0);
            let mut wav = hound::WavReader::open(&path)?;
            ensure!(wav.spec().sample_rate == 24000 && wav.duration() <= 240000);
            ensure!(
                wav.samples::<i16>()
                    .any(|s| s.is_ok_and(|s| s.unsigned_abs() >= 328))
            );
            let clip = CachedClip {
                inode: meta.ino(),
                modified: meta.modified()?,
                wav: fs::read(&path)?,
            };
            clips.insert(path, clip);
        }
    }
    Ok(clips)
}

async fn exercise_voice(root: &Path) -> Result<PathBuf> {
    create_test_voice(root, "42").await?;
    configure(root).await?;
    let voice = root.join("data/kirika/voices/test");
    let wav = voice.join("reference.wav");
    let script = voice.join("reference.txt");
    let original = fs::read(&wav)?;
    let transcript = fs::read(&script)?;
    let original_cache = cache(root)?;
    ensure!(original_cache.len() == 7);
    configure(root).await?;
    ensure!(fs::read(&wav)? == original && cache(root)? == original_cache);
    eprintln!("Reconfiguration kept the voice and all seven cached prompts");

    fs::rename(&wav, root.join("backup.wav"))?;
    refuses(
        root,
        &["setup", "local", "--configure-only"],
        "incomplete voice",
    )
    .await?;
    refuses(root, &["serve", "--port", "0"], "reference.wav").await?;
    refuses(
        root,
        &["speak", "--output", "/dev/null", "test"],
        "reference.wav",
    )
    .await?;
    ensure!(!wav.exists() && fs::read(&script)? == transcript);
    fs::rename(root.join("backup.wav"), &wav)?;
    configure(root).await?;
    ensure!(fs::read(&wav)? == original && cache(root)? == original_cache);
    eprintln!("Missing WAV rejected, restored voice reused");

    // Generate a different synthetic recording at exactly the same location.
    fs::rename(&voice, voice.with_file_name("alternate"))?;
    create_test_voice(root, "77").await?;
    configure(root).await?;
    ensure!(fs::read(&wav)? != original && fs::read(&script)? == transcript);
    let both = cache(root)?;
    ensure!(both.len() == 2 * original_cache.len());
    let second = both
        .keys()
        .find(|path| !original_cache.contains_key(*path))
        .context("no new cache")?
        .parent()
        .unwrap();
    for (path, clip) in original_cache {
        ensure!(both.get(&path) == Some(&clip));
        ensure!(both[&second.join(path.file_name().unwrap())].wav != clip.wav);
    }
    eprintln!("Same transcript and new WAV produced seven new clips");
    Ok(second.to_owned())
}

async fn serve(root: &Path, run: &str) -> Result<(Child, String)> {
    let (mut server, port) = listen(
        local(root)
            .args(["serve", "--isolated-dir"])
            .arg(root.join(run)),
    )
    .await?;
    ready(&mut server, root, &port).await?;
    Ok((server, port))
}

// Only inspect direct children of the CLI process spawned by this test.
fn children(server: &Child) -> Result<BTreeMap<String, u32>> {
    let pid = server.id().context("server exited")?;
    let pids = fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"))?;
    let mut children = BTreeMap::new();
    for pid in pids.split_whitespace() {
        if let Ok(name) = fs::read_to_string(format!("/proc/{pid}/comm")) {
            children.insert(name.trim().to_owned(), pid.parse()?);
        }
    }
    Ok(children)
}

async fn stopped(pids: &BTreeMap<String, u32>) -> Result<()> {
    timeout(Duration::from_secs(5), async {
        while pids
            .values()
            .any(|pid| PathBuf::from(format!("/proc/{pid}")).exists())
        {
            sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .with_context(|| format!("check for surviving subprocesses {pids:?}"))?;
    Ok(())
}

async fn interrupt(root: &Path, mut server: Child, port: &str, force: bool) -> Result<()> {
    let job = cli(
        root,
        port,
        &[
            "speak",
            "--http",
            "This is a test of stopping the server during active playback.",
        ],
    )
    .await?;
    let id = job["id"].as_str().context("missing job ID")?;
    let active = loop {
        let state = cli(root, port, &["status", id]).await?;
        ensure!(
            state["state"] != "played" && state["state"] != "failed",
            "{state}"
        );
        let active = children(&server)?;
        if state["state"] == "playing"
            && ["pw-play", "pw-record", "pw-profiler", "audiocpp_server"]
                .iter()
                .all(|name| active.contains_key(*name))
        {
            break active;
        }
        sleep(Duration::from_millis(50)).await;
    };
    eprintln!("Stopping active server (force={force}), tracking {active:?}");
    if force {
        server.kill().await?;
    } else {
        signal(server.id().unwrap(), "-INT").await?;
        ensure!(server.wait().await?.success());
    }
    stopped(&active).await?;
    ensure!(std::net::TcpStream::connect(format!("127.0.0.1:{port}")).is_err());
    Ok(())
}

async fn interrupt_standalone(root: &Path) -> Result<()> {
    let path = root.join("cancelled.wav");
    let mut speech = local(root)
        .args(["speak", "This speech should be cancelled.", "--output"])
        .arg(&path)
        .stderr(Stdio::piped())
        .spawn()?;
    let active = loop {
        ensure!(
            speech.try_wait()?.is_none(),
            "standalone command exited early"
        );
        let active = children(&speech)?;
        if active.contains_key("audiocpp_server")
            && fs::read_dir(root.join("runtime"))?.next().is_some()
        {
            break active;
        }
        sleep(Duration::from_millis(25)).await;
    };
    signal(speech.id().unwrap(), "-INT").await?;
    let out = speech.wait_with_output().await?;
    ensure!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("interrupted"));
    stopped(&active).await?;
    ensure!(!path.exists() && fs::read_dir(root.join("runtime"))?.next().is_none());
    eprintln!("Ctrl+C cancelled standalone inference without leaving a partial WAV");
    Ok(())
}

async fn lifecycle(root: &Path) -> Result<()> {
    let second = exercise_voice(root).await?;
    interrupt_standalone(root).await?;
    let token = fs::read(root.join("kirika/token"))?;
    let before = cache(root)?;
    let missing = second.join("intro.wav");
    let corrupt = second.join("invalid-text.wav");
    fs::remove_file(&missing)?;
    fs::write(&corrupt, b"truncated")?;
    let (server, port) = serve(root, "first").await?;
    let after = cache(root)?;
    ensure!(after.len() == before.len());
    for (path, clip) in before {
        if path == missing || path == corrupt {
            ensure!(after[&path].modified != clip.modified);
        } else {
            ensure!(
                after[&path] == clip,
                "unexpected rewrite of {}",
                path.display()
            );
        }
    }
    eprintln!("Startup repaired only the missing and corrupt clips");
    let catalog = cli(root, &port, &["voices", "list"]).await?;
    ensure!(catalog == serde_json::json!({"default_voice":"test","voices":["alternate","test"]}));
    let worker = children(&server)?["audiocpp_server"];
    notification(
        root,
        &port,
        &root.join("first"),
        &[
            "--voice",
            "alternate",
            "--emotion",
            "elation",
            "--sfx",
            "laughter",
            "--speed",
            "fast",
            "--pitch",
            "high",
            "All tests passed!",
        ],
        false,
    )
    .await?;
    notification(
        root,
        &port,
        &root.join("first"),
        &[
            "--voice",
            "test",
            "--style",
            "whispering",
            "The build is ready.",
        ],
        false,
    )
    .await?;
    notification(root, &port, &root.join("first"), &["　"], true).await?;
    ensure!(children(&server)?["audiocpp_server"] == worker);
    refuses(root, &["serve", "--port", "0"], "worker lock").await?;
    refuses(
        root,
        &["speak", "--output", "/dev/null", "test"],
        "worker lock",
    )
    .await?;
    interrupt(root, server, &port, false).await?;
    let runtime = root.join("runtime");
    ensure!(fs::read_dir(&runtime)?.next().is_none());

    let (server, port) = serve(root, "second").await?;
    interrupt(root, server, &port, true).await?;
    let stale = fs::read_dir(&runtime)?
        .next()
        .context("missing runtime")??
        .path();
    ensure!(stale.join("worker.json").exists() && stale.join("worker.sock").exists());

    let (mut server, port) = serve(root, "third").await?;
    let worker = children(&server)?["audiocpp_server"];
    signal(worker, "-KILL").await?;
    timeout(Duration::from_secs(10), async {
        loop {
            let response = local(root)
                .args(["status", "--port", &port])
                .output()
                .await?;
            if !response.status.success() {
                let state: Value = serde_json::from_slice(&response.stdout)?;
                ensure!(
                    state["model"] == "unavailable" && state["ready"] == false,
                    "{state}"
                );
                return Ok::<_, anyhow::Error>(());
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .context("worker loss went undetected")??;
    ready(&mut server, root, &port).await?;
    ensure!(children(&server)?["audiocpp_server"] != worker);
    notification(
        root,
        &port,
        &root.join("third"),
        &["--voice", "alternate", "テストが12件すべて成功しました。"],
        false,
    )
    .await?;
    let active = children(&server)?;
    stop(server).await?;
    stopped(&active).await?;
    ensure!(fs::read_dir(runtime)?.next().is_none());
    ensure!(cache(root)? == after && fs::read(root.join("kirika/token"))? == token);
    Ok(())
}

#[tokio::test]
#[ignore = "requires installed Higgs workers, GPU, PipeWire, loopback and Linux procfs"]
async fn voice_cache_and_cli_recovery() -> Result<()> {
    let _gpu = GPU.lock().await;
    let host = config_root().join("kirika");
    let lock = fs::File::open(host.join("worker.lock"))?;
    lock.try_lock()
        .context("stop the resident server before testing")?;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir(root.join("kirika"))?;
    fs::DirBuilder::new()
        .mode(0o700)
        .create(root.join("runtime"))?;
    // Only borrow model and worker settings. Create and select a fresh test
    // voice in the isolated data home before opening any reference.
    fs::copy(host.join("config.toml"), root.join("kirika/config.toml"))?;
    timeout(Duration::from_secs(360), lifecycle(root)).await?
}
