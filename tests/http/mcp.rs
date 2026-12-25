//! Exercise the built binary through actual, line-delimited JSON-RPC pipes.
use super::*;
use serde_json::json;
#[path = "../fixtures/mcp.rs"]
mod fixture;
use fixture::Adapter;

impl Adapter {
    async fn connect(config: &Path, port: &str, version: &str) -> Result<Self> {
        Self::launch(kirika(config).args(["mcp", "--port", port]), version).await
    }
}

#[tokio::test]
async fn interrupt_while_waiting_for_mcp_input() -> Result<()> {
    use std::{fs::File, io::Write, os::fd::OwnedFd, os::unix::net::UnixStream};

    let tmp = tempfile::tempdir()?;
    // Like a terminal, a socket makes rmcp use its blocking stdin reader.
    let (input, output) = UnixStream::pair()?;
    let mut writer = File::from(OwnedFd::from(output));
    let mut process = kirika(tmp.path())
        .arg("mcp")
        .stdin(OwnedFd::from(input))
        .stdout(Stdio::piped())
        .spawn()?;

    // A pre-initialization ping confirms the adapter is running. Keep stdin open.
    let ping = json!({"jsonrpc":"2.0","id":1,"method":"ping"});
    writeln!(writer, "{ping}")?;
    let mut replies = BufReader::new(process.stdout.take().unwrap()).lines();
    let reply = timeout(Duration::from_secs(5), replies.next_line())
        .await??
        .context("adapter closed stdout")?;
    assert_eq!(serde_json::from_str::<Value>(&reply)?["result"], json!({}));

    signal(process.id().context("missing adapter PID")?, "-INT").await?;
    let status = timeout(Duration::from_secs(2), process.wait())
        .await
        .context("SIGINT did not stop the adapter with stdin open")??;
    assert!(!status.success());
    Ok(())
}

#[tokio::test]
async fn discovery_and_errors_need_no_service_or_worker() -> Result<()> {
    timeout(Duration::from_secs(10), async {
        let tmp = tempfile::tempdir()?;
        let mut adapter = Adapter::connect(tmp.path(), "8765", "2025-11-25").await?;
        let list = adapter.rpc("tools/list", json!({})).await?;
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 7);
        let caps = tools
            .iter()
            .find(|t| t["name"] == "voice_capabilities")
            .unwrap();
        assert_eq!(caps["annotations"]["readOnlyHint"], true);
        let input = &caps["inputSchema"];
        assert!(input["properties"]["voice"].is_object());
        assert!(input["properties"]["profile"].is_object());
        assert!(input.get("required").is_none());
        assert_eq!(input["additionalProperties"], false);
        let voices = tools.iter().find(|t| t["name"] == "list_voices").unwrap();
        assert_eq!(voices["annotations"]["readOnlyHint"], true);
        assert_eq!(voices["inputSchema"]["type"], "object");
        assert_eq!(voices["inputSchema"]["properties"], json!({}));
        assert!(voices["inputSchema"].get("required").is_none());
        assert_eq!(voices["inputSchema"]["additionalProperties"], false);
        let speak = tools.iter().find(|t| t["name"] == "speak").unwrap();
        let schema = &speak["inputSchema"];
        for field in [
            "voice", "emotion", "sfx", "style", "speed", "pitch", "event_id",
        ] {
            assert!(schema["properties"][field].is_object(), "{field}");
        }
        assert_eq!(
            schema["$defs"]["Emotion"]["enum"].as_array().unwrap().len(),
            21
        );
        assert_eq!(schema["$defs"]["Sfx"]["enum"].as_array().unwrap().len(), 9);
        for (name, required, readonly) in [("speak", "text", false), ("speech_status", "id", true)]
        {
            let tool = tools.iter().find(|t| t["name"] == name).unwrap();
            assert_eq!(tool["inputSchema"]["required"], json!([required]));
            assert_eq!(tool["inputSchema"]["additionalProperties"], false);
            assert_eq!(tool["annotations"]["readOnlyHint"], readonly);
        }
        for (name, args) in [
            ("speak", json!({"text":"x","port":81})),
            ("speak", json!({"text":"x","voice":"../other"})),
            ("speak", json!({"text":"x","style":"<|style:singing|>"})),
            ("list_voices", json!({"server":"unused"})),
            ("voice_capabilities", json!({"voice":"../private"})),
            ("voice_capabilities", json!({"profile":"bad profile"})),
            ("voice_capabilities", json!({"text":"private"})),
        ] {
            let invalid = adapter
                .rpc("tools/call", json!({"name":name,"arguments":args}))
                .await?;
            assert!(invalid["error"].is_object() || invalid["result"]["isError"] == true);
            assert!(invalid["result"]["structuredContent"].is_null());
        }
        let no_token = adapter.call("speak", json!({"text":"test"}), true).await?;
        assert_eq!(no_token["error"], "credential_unavailable");
        let no_token = adapter.call("list_voices", json!({}), true).await?;
        assert_eq!(no_token["error"], "credential_unavailable");
        let invalid = adapter
            .call("speech_status", json!({"id":"../ready"}), true)
            .await?;
        assert_eq!(invalid["error"], "invalid_job_id");
        assert!(adapter.rpc("ping", json!({})).await?["result"].is_object());
        adapter.close().await?;
        assert!(!tmp.path().join("kirika").exists());
        Ok(())
    })
    .await?
}

#[tokio::test]
#[ignore = "requires a second loopback address to represent the desktop"]
async fn remote_cli_and_adapter_share_the_desktop_queue() -> Result<()> {
    timeout(Duration::from_secs(15), async {
        let desktop = tempfile::tempdir()?;
        let laptop = tempfile::tempdir()?;
        let address = Ipv4Addr::new(127, 0, 0, 2);
        let (server, port) = listen_on(
            simulator(desktop.path()).args(["--bind", "127.0.0.2"]),
            address,
            "0",
        )
        .await?;

        // The laptop has just the client executable and a private token, no local setup or GPU.
        let config = laptop.path().join("unused-config");
        let token = laptop.path().join("desktop.token");
        let remote = format!("{address}:{port}");
        let mut adapter = Adapter::launch(
            kirika(&config)
                .env_remove("HOME")
                .env_remove("XDG_CONFIG_HOME")
                .args([
                    "mcp",
                    "--server",
                    &format!("http://{remote}"),
                    "--token-file",
                ])
                .arg(&token)
                .env("KIRIKA_SERVER", "invalid address")
                .env("KIRIKA_TOKEN_FILE", "missing"),
            "2025-11-25",
        )
        .await?;
        let args = json!({
            "text":"テストが完了しました。","event_id":"laptop-1",
            "voice":"kirika", "emotion":"relief", "sfx":"sigh",
            "style":"whispering", "speed":"very_slow", "pitch":"low"
        });
        let missing = adapter.call("speak", args.clone(), true).await?;
        assert_eq!(missing["error"], "credential_unavailable");
        let file = tempfile::NamedTempFile::new_in(laptop.path())?;
        std::fs::write(file.path(), "x".repeat(43))?;
        file.persist(&token)?;
        let denied = adapter.call("speak", args.clone(), true).await?;
        assert_eq!(denied["http_status"], 401);
        std::fs::copy(desktop.path().join("kirika/token"), &token)?;
        let voices = adapter.call("list_voices", json!({}), false).await?;
        assert_eq!(
            voices,
            json!({"default_voice":"test","voices":["kirika","test"]})
        );
        let caps = adapter.call("voice_capabilities", json!({}), false).await?;
        assert_eq!(caps["voice"], voices["default_voice"]);
        assert!(
            caps["emotion"]["supported"]
                .as_array()
                .unwrap()
                .contains(&json!("anger"))
        );
        let missing = adapter
            .call("voice_capabilities", json!({"voice":"absent"}), true)
            .await?;
        assert_eq!(missing["error"], "unknown_voice");
        assert_eq!(missing["http_status"], 422);
        assert!(missing.get("id").is_none());
        let listed = kirika(&config)
            .env("KIRIKA_SERVER", &remote)
            .env("KIRIKA_TOKEN_FILE", &token)
            .args(["voices", "list"])
            .output()
            .await?;
        assert!(listed.status.success());
        assert_eq!(serde_json::from_slice::<Value>(&listed.stdout)?, voices);
        assert_eq!(std::str::from_utf8(&listed.stdout)?.lines().count(), 1);
        let pretty = kirika(&config)
            .env("KIRIKA_SERVER", &remote)
            .env("KIRIKA_TOKEN_FILE", &token)
            .args(["voices", "list", "--json"])
            .output()
            .await?;
        assert!(pretty.status.success());
        assert_eq!(serde_json::from_slice::<Value>(&pretty.stdout)?, voices);
        assert!(std::str::from_utf8(&pretty.stdout)?.lines().count() > 1);
        let plain = kirika(&config)
            .env("KIRIKA_SERVER", &remote)
            .env("KIRIKA_TOKEN_FILE", &token)
            .args(["voices", "list", "--plain"])
            .output()
            .await?;
        assert!(plain.status.success());
        assert!(String::from_utf8(plain.stdout)?.contains("kirika  test ★"));

        let ready = kirika(&config)
            .args([
                "status",
                "--server",
                "127.0.0.2",
                "--port",
                &port,
                "--token-file",
            ])
            .arg(&token)
            .output()
            .await?;
        ensure!(
            ready.status.success(),
            "{}",
            String::from_utf8_lossy(&ready.stderr)
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&ready.stdout)?["ready"],
            true
        );
        let sent = kirika(&config)
            .env("KIRIKA_SERVER", &remote)
            .env("KIRIKA_TOKEN_FILE", &token)
            .args([
                "speak",
                #[cfg(feature = "server")]
                "--http",
                "--event-id",
                "laptop-1",
                "--voice",
                "kirika",
                "--emotion",
                "relief",
                "--sfx",
                "sigh",
                "--style",
                "whispering",
                "--speed",
                "very_slow",
                "--pitch",
                "low",
                "テストが完了しました。",
            ])
            .output()
            .await?;
        ensure!(
            sent.status.success(),
            "{}",
            String::from_utf8_lossy(&sent.stderr)
        );
        let first: Value = serde_json::from_slice(&sent.stdout)?;
        let replay = adapter.call("speak", args.clone(), false).await?;
        assert_eq!(replay["id"], first["id"]);
        assert_eq!(replay["replayed"], true);
        let mut changed = args;
        changed["voice"] = json!("test");
        assert_eq!(
            adapter.call("speak", changed, true).await?["http_status"],
            409
        );
        let unknown = adapter
            .call("speak", json!({"voice":"unlisted","text":"hello"}), true)
            .await?;
        assert_eq!(unknown["error"], "unknown_voice");
        assert_eq!(unknown["http_status"], 422);
        let job = adapter
            .call("speech_status", json!({"id":first["id"]}), false)
            .await?;
        assert_eq!(job["id"], first["id"]);

        let invalid = adapter.rpc("tools/call",json!({
            "name":"speak","arguments":{"text":"test","server":"another-host","token_file":"other"}
        })).await?;
        assert!(invalid["error"].is_object() || invalid["result"]["isError"] == true);
        adapter.close().await?;
        assert!(!config.exists());
        stop(server).await
    })
    .await?
}

#[tokio::test]
#[ignore = "requires a second loopback address to represent the desktop"]
async fn saved_desktop_settings_work_across_cli_and_mcp_sessions() -> Result<()> {
    timeout(Duration::from_secs(15), async {
        let desktop = tempfile::tempdir()?;
        let laptop = tempfile::tempdir()?;
        let root = laptop.path();
        let address = Ipv4Addr::new(127, 0, 0, 2);
        let (server, port) = listen_on(
            simulator(desktop.path()).args(["--bind", "127.0.0.2"]),
            address,
            "0",
        )
        .await?;
        let remote = format!("{address}:{port}");
        let token = root.join("desktop.token");
        std::fs::copy(desktop.path().join("kirika/token"), &token)?;
        let saved = kirika(root)
            .current_dir(root)
            .args([
                "config",
                "--server",
                &remote,
                "--token-file",
                "desktop.token",
            ])
            .output()
            .await?;
        assert!(saved.status.success());

        // Client commands and the adapter start independently, in a different directory.
        let mut adapter = Adapter::launch(kirika(root).arg("mcp"), "2025-11-25").await?;
        let sent = kirika(root)
            .args(["notify", "Testing the saved destination."])
            .output()
            .await?;
        ensure!(
            sent.status.success(),
            "{}",
            String::from_utf8_lossy(&sent.stderr)
        );
        let receipt: Value = serde_json::from_slice(&sent.stdout)?;
        let job = adapter
            .call("speech_status", json!({"id":receipt["id"]}), false)
            .await?;
        assert_eq!(job["id"], receipt["id"]);
        let second = adapter
            .call("speak", json!({"text":"テストが完了しました。"}), false)
            .await?;
        let status = kirika(root)
            .env("KIRIKA_PLAYBACK", "unused-for-status")
            .args(["status", second["id"].as_str().context("missing job ID")?])
            .output()
            .await?;
        assert!(status.status.success());
        assert_eq!(
            serde_json::from_slice::<Value>(&status.stdout)?["id"],
            second["id"]
        );
        adapter.close().await?;

        // Override each setting independently and leave the saved values intact.
        let missing = kirika(root)
            .env("KIRIKA_TOKEN_FILE", "missing")
            .arg("status")
            .output()
            .await?;
        assert!(!missing.status.success());
        let invalid = kirika(root)
            .env("KIRIKA_SERVER", "bad address")
            .arg("status")
            .output()
            .await?;
        assert!(!invalid.status.success());
        let flags = kirika(root)
            .env("KIRIKA_SERVER", "bad address")
            .args(["status", "--server", "127.0.0.2", "--port", &port])
            .output()
            .await?;
        assert!(flags.status.success());
        assert!(kirika(root).arg("status").output().await?.status.success());
        assert!(!root.join("kirika/worker.lock").exists());
        stop(server).await
    })
    .await?
}

#[tokio::test]
#[ignore = "requires a loopback socket"]
async fn two_adapters_share_http_jobs_and_reconnect() -> Result<()> {
    timeout(Duration::from_secs(15), async {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let (server, port) = start(root).await?;
        let mut a = Adapter::connect(root, &port, "2025-06-18").await?;
        let mut b = Adapter::connect(root, &port, "2025-11-25").await?;
        let args = json!({"text":"ビルドが完了しました。","event_id":"build-8"});
        let first = a.call("speak", args.clone(), false).await?;
        assert_eq!(first["state"], "queued");
        assert_eq!(first["replayed"], false);
        assert!(!first.to_string().contains("ビルド"));
        let replay = b.call("speak", args.clone(), false).await?;
        assert_eq!(replay["replayed"], true);
        assert_eq!(replay["id"], first["id"]);
        let http = cli(
            root,
            &port,
            &[
                "speak",
                "--http",
                "--event-id",
                "build-8",
                "ビルドが完了しました。",
            ],
        )
        .await?;
        assert_eq!(http["id"], first["id"]);
        assert_eq!(http["replayed"], true);
        let conflict = b
            .call("speak", json!({"text":"other","event_id":"build-8"}), true)
            .await?;
        assert_eq!(conflict["http_status"], 409);
        let bad = a.call("speak", json!({"text":" "}), true).await?;
        assert_eq!(bad["http_status"], 422);
        assert!(bad["id"].is_string());
        for (id, state) in [(&first["id"], "played"), (&bad["id"], "failed")] {
            loop {
                let job = b.call("speech_status", json!({"id":id}), false).await?;
                if matches!(job["state"].as_str(), Some("played" | "failed")) {
                    assert_eq!(job["state"], state);
                    assert_eq!(job["fallback_played"], state == "failed");
                    break;
                }
                sleep(Duration::from_millis(30)).await;
            }
        }
        stop(server).await?;
        let down = a.call("speak", args.clone(), true).await?;
        assert_eq!(down["error"], "service_unreachable");
        std::fs::remove_file(root.join("kirika/token"))?;
        let (server, _) = listen_at(&mut simulator(root), &port).await?;
        let expired = b
            .call("speech_status", json!({"id":first["id"]}), true)
            .await?;
        assert_eq!(expired["http_status"], 404);
        let new = a.call("speak", args, false).await?;
        assert_ne!(new["id"], first["id"]);
        a.close().await?;
        b.close().await?;
        assert_eq!(cli(root, &port, &["status"]).await?["ready"], true);
        stop(server).await
    })
    .await?
}

#[tokio::test]
#[ignore = "requires a loopback socket"]
async fn remote_playback_streams_to_the_adapter_and_cli() -> Result<()> {
    use std::{fs, os::unix::fs::PermissionsExt};
    timeout(Duration::from_secs(15), async {
        let desktop = tempfile::tempdir()?;
        let laptop = tempfile::tempdir()?;
        let root = laptop.path();
        // The player deliberately writes to stdout to catch MCP protocol pollution.
        let player = root.join("pw-play");
        fs::write(
            &player,
            r#"#!/bin/sh
echo "player output"
echo "$*" >> "$XDG_CONFIG_HOME/args"
/bin/cat >> "$XDG_CONFIG_HOME/audio"
exit "${PLAYER_EXIT:-0}"
"#,
        )?;
        fs::set_permissions(&player, fs::Permissions::from_mode(0o700))?;
        let client = || {
            let mut cmd = kirika(root);
            cmd.env("PATH", root);
            cmd
        };
        let launch = |headless: bool| {
            let mut cmd = simulator(desktop.path());
            cmd.args(["--synthesis-ms", "10", "--playback-ms", "20"]);
            if headless {
                cmd.arg("--headless");
            }
            cmd
        };
        let (server, port) = listen(&mut launch(true)).await?;
        let token = root.join("desktop.token");
        fs::copy(desktop.path().join("kirika/token"), &token)?;
        let saved = client()
            .args([
                "config",
                "--server",
                &format!("127.0.0.1:{port}"),
                "--playback",
                "client",
                "--token-file",
            ])
            .arg(&token)
            .output()
            .await?;
        ensure!(saved.status.success());
        let status = cli(root, &port, &["status"]).await?;
        assert_eq!(status["ready"], true);
        assert_eq!(status["audio"], "disabled");
        for destination in ["server", "both"] {
            let refused = client()
                .env("KIRIKA_PLAYBACK", destination)
                .args(["speak", "--http", "Should not play."])
                .output()
                .await?;
            assert!(!refused.status.success());
            assert_eq!(
                serde_json::from_slice::<Value>(&refused.stdout)?["error"],
                "unavailable"
            );
        }

        let mut adapter = Adapter::launch(client().arg("mcp"), "2025-11-25").await?;
        let args = json!({"text":"Done.", "event_id":"stream-1"});
        let first = adapter.call("speak", args.clone(), false).await?;
        assert_eq!(first["state"], "played");
        assert_eq!(first["playback"], "client");
        assert_eq!(first["replayed"], false);
        assert_eq!(fs::read(root.join("audio"))?, vec![0; 20 * 48]);
        assert_eq!(
            fs::read_to_string(root.join("args"))?.trim(),
            "--raw --rate 24000 --channels 1 --format s16 --latency 20ms -"
        );
        let replay = cli(
            root,
            &port,
            &["speak", "--http", "--event-id", "stream-1", "Done."],
        )
        .await?;
        assert_eq!(replay["id"], first["id"]);
        assert_eq!(replay["replayed"], true);
        assert_eq!(fs::metadata(root.join("audio"))?.len(), 20 * 48);

        let fallback = adapter.call("speak", json!({"text":" "}), true).await?;
        assert_eq!(fallback["error"], "invalid_text");
        assert_eq!(fallback["http_status"], 422);
        assert_eq!(fallback["fallback_played"], true);
        assert_eq!(fs::metadata(root.join("audio"))?.len(), 2 * 20 * 48);

        let failed = client()
            .env("PLAYER_EXIT", "1")
            .args(["speak", "--http", "Failure."])
            .output()
            .await?;
        assert!(!failed.status.success());
        let failed: Value = serde_json::from_slice(&failed.stdout)?;
        assert_eq!(failed["error"], "playback_failed");
        let job = adapter
            .call("speech_status", json!({"id":failed["id"]}), false)
            .await?;
        assert_eq!(job["state"], "failed");
        assert_eq!(job["error"], "playback_failed");
        adapter.close().await?;
        stop(server).await?;

        let (server, port) = listen(&mut launch(false)).await?;
        let output = client()
            .env("KIRIKA_PLAYBACK", "server")
            .args([
                "speak",
                "--http",
                "--port",
                &port,
                "--playback",
                "both",
                "Both.",
            ])
            .output()
            .await?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let both: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(both["state"], "played");
        assert_eq!(both["playback"], "both");
        assert_eq!(fs::metadata(root.join("audio"))?.len(), 4 * 20 * 48);
        stop(server).await
    })
    .await?
}

#[tokio::test]
#[ignore = "requires loopback"]
async fn queue_controls_wait_export_and_diagnosis() -> Result<()> {
    timeout(Duration::from_secs(20), exercise_controls()).await?
}

async fn exercise_controls() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    std::fs::create_dir(root.join("kirika"))?;
    std::fs::write(
        root.join("kirika/notifications.toml"),
        "[profiles.success]\nvoice='kirika'\nemotion='elation'\nvolume=65\n",
    )?;
    let (server, port) =
        listen(simulator(root).args(["--synthesis-ms", "10", "--playback-ms", "1000"])).await?;
    let mut adapter = Adapter::connect(root, &port, "2025-11-25").await?;
    let caps = adapter
        .call("voice_capabilities", json!({"profile":"success"}), false)
        .await?;
    assert_eq!(caps["voice"], "kirika");
    assert_eq!(caps["profile"]["emotion"], "elation");
    assert_eq!(caps["profile"]["volume"], 65);
    assert_eq!(caps["profile"]["compatible"], true);
    let overridden = adapter
        .call(
            "voice_capabilities",
            json!({"profile":"success","voice":"test"}),
            false,
        )
        .await?;
    assert_eq!(overridden["voice"], "test");
    assert_eq!(overridden["profile"]["emotion"], "elation");
    let doctor = cli(root, &port, &["doctor", "remote", "--json"]).await?;
    assert_eq!(doctor["ok"], true);
    for flag in ["--plain", "--json"] {
        let missing = kirika(root)
            .args(["status", "missing", "--port", &port, flag])
            .output()
            .await?;
        assert!(!missing.status.success());
        let body = String::from_utf8(missing.stdout)?;
        if flag == "--json" {
            assert_eq!(body, format!("{:#}\n", json!({"error":"unknown_job"})));
        } else {
            assert_eq!(body, "Error  unknown_job\n");
        }
    }
    for (args, expected) in [
        (&["doctor", "remote"][..], "[ok]"),
        (&["queue"][..], "Queue is empty."),
        (&["status"][..], "simulated"),
    ] {
        let plain = kirika(root)
            .args(args)
            .args(["--port", &port, "--plain"])
            .output()
            .await?;
        assert!(plain.status.success());
        let text = String::from_utf8(plain.stdout)?;
        assert!(text.contains(expected) && !text.contains('{'), "{text}");
    }
    let wait = cli(
        root,
        &port,
        &[
            "speak",
            "--http",
            "--wait",
            "--profile",
            "success",
            "--expires-in",
            "15s",
            "Ready.",
        ],
    )
    .await?;
    assert_eq!(wait["state"], "played");
    let bad = kirika(root)
        .args([
            "speak",
            "--http",
            "--port",
            &port,
            "--event-id",
            " test ",
            "bad",
        ])
        .output()
        .await?;
    assert!(!bad.status.success());
    assert!(bad.stdout.is_empty());
    let monitored = adapter.call(
        "speak",
        json!({"text":"Ready.", "profile":"success", "priority":"urgent", "wait":true, "language":"ja"}),
        false,
    ).await?;
    assert_eq!(monitored["state"], "played");
    let first = adapter
        .call("speak", json!({"text":"Private message."}), false)
        .await?;
    let pending = adapter
        .call(
            "speak",
            json!({"text":"Private next.","group":"tests","event_id":"original"}),
            false,
        )
        .await?;
    let view = adapter.call("speech_queue", json!({}), false).await?;
    assert_eq!(view["profiles"], json!(["success"]));
    assert!(!view.to_string().contains("Private"));
    assert_eq!(view["active"]["id"], first["id"]);
    assert_eq!(view["pending"][0]["id"], pending["id"]);
    let plain = kirika(root)
        .args(["queue", "--port", &port, "--plain"])
        .output()
        .await?;
    let table = String::from_utf8(plain.stdout)?;
    assert!(table.contains("PRIORITY") && !table.contains("Private"));
    assert!(table.contains(first["id"].as_str().unwrap()));
    assert!(table.contains(pending["id"].as_str().unwrap()));
    let cancelled = adapter
        .call("cancel_speech", json!({"id":pending["id"]}), false)
        .await?;
    assert_eq!(cancelled["state"], "cancelled");
    let replay = adapter
        .call(
            "speak",
            json!({"text":"Private next.","group":"tests","event_id":"original"}),
            true,
        )
        .await?;
    assert_eq!(replay["error"], "cancelled");
    let stop_result = adapter.call("stop_speech", json!({}), false).await?;
    assert_eq!(stop_result["cancelled"], 1);
    assert_eq!(cli(root, &port, &["queue"]).await?["depth"], 0);
    let muted = cli(root, &port, &["mute", "--for", "30m"]).await?;
    assert_eq!(muted["muted"], true);
    assert_eq!(
        adapter
            .call("speak", json!({"text":"Silent."}), true)
            .await?["error"],
        "muted"
    );
    let output = root.join("audio.wav");
    let exported = cli(
        root,
        &port,
        &[
            "speak",
            "--http",
            "--output",
            output.to_str().unwrap(),
            "--event-id",
            "wav",
            "Silent.",
        ],
    )
    .await?;
    assert_eq!(exported["state"], "streamed");
    let wav = hound::WavReader::open(&output)?;
    assert_eq!(wav.duration(), 24000);
    let replay_path = root.join("another.wav");
    let repeated = kirika(root)
        .args([
            "speak",
            "--http",
            "--port",
            &port,
            "--output",
            replay_path.to_str().unwrap(),
            "--event-id",
            "wav",
            "Silent.",
        ])
        .output()
        .await?;
    assert!(!repeated.status.success());
    assert!(!replay_path.exists());
    assert_eq!(cli(root, &port, &["unmute"]).await?["muted"], false);
    adapter.close().await?;
    stop(server).await
}

#[tokio::test]
#[ignore = "requires loopback"]
async fn failed_server_retries_fail_for_cli_and_mcp() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let (server, port) = listen(simulator(root).args([
        "--simulate-failure",
        "synthesis",
        "--synthesis-ms",
        "10",
        "--playback-ms",
        "20",
    ]))
    .await?;
    let mut adapter = Adapter::connect(root, &port, "2025-11-25").await?;
    for flag in [true, false] {
        let mut cmd = kirika(root);
        cmd.args([
            "speak",
            "--http",
            "--port",
            &port,
            "--event-id",
            "failed",
            "Fail.",
        ]);
        if flag {
            cmd.arg("--wait");
        }
        let out = cmd.output().await?;
        assert!(!out.status.success());
        let job: Value = serde_json::from_slice(&out.stdout)?;
        assert_eq!(job["state"], "failed");
        assert_eq!(job["error"], "synthesis_failed");
        assert_eq!(job["replayed"], !flag);
    }
    let retry = adapter
        .call("speak", json!({"text":"Fail.","event_id":"failed"}), true)
        .await?;
    assert_eq!(retry["error"], "synthesis_failed");
    adapter.close().await?;
    stop(server).await
}
