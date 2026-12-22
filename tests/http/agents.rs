//! Real client transports with no cloud model call. Each CLI gets a disposable home.
//! Run with the agent-tests feature and explicit paths to both clients.
use super::*;
use anyhow::bail;
use axum::{Json, Router, routing::post};
use serde_json::json;
use std::{env, fs};
use tokio::{
    io::{AsyncWriteExt, Lines},
    process::ChildStdout,
};

const BIN: &str = env!("CARGO_BIN_EXE_kirika");
struct Host {
    home: PathBuf,
    port: String,
}

impl Host {
    fn app(&self, bin: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut c = Command::new(bin);
        c.kill_on_drop(true)
            .current_dir(&self.home)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.home)
            .env("CODEX_HOME", self.home.join(".codex"))
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("CLAUDE_CONFIG_DIR", self.home.join(".claude"))
            .env("LANG", "C.UTF-8")
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            .env("DISABLE_AUTOUPDATER", "1")
            .env("DISABLE_TELEMETRY", "1")
            .env("ENABLE_TOOL_SEARCH", "false")
            .env("DISABLE_PROMPT_CACHING", "1");
        c
    }

    // Call the configured MCP server on an ephemeral thread without submitting a prompt.
    async fn codex(&self) -> Result<Value> {
        let codex = env::var("KIRIKA_TEST_CODEX")?;
        let config = format!("XDG_CONFIG_HOME={}", self.home.join(".config").display());
        let add = self
            .app(&codex)
            .args([
                "mcp", "add", "kirika", "--env", &config, "--", BIN, "mcp", "--port", &self.port,
            ])
            .status()
            .await?;
        ensure!(add.success());
        let mut child = self
            .app(&codex)
            .arg("app-server")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let info = json!({"clientInfo":{"name":"kirika_test","version":"0.1"},"capabilities":{"experimentalApi":true}});
        rpc(&mut child, &mut lines, 1, "initialize", info).await?;
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"{\"method\":\"initialized\"}\n")
            .await?;
        let thread = rpc(
            &mut child,
            &mut lines,
            2,
            "thread/start",
            json!({"ephemeral":true,"cwd":self.home}),
        )
        .await?;
        let thread_id = thread["thread"]["id"]
            .as_str()
            .context("missing test thread")?;
        for n in 0..40 {
            let state = rpc(
                &mut child,
                &mut lines,
                3 + n,
                "mcpServerStatus/list",
                json!({}),
            )
            .await?;
            if state.to_string().contains("speech_status") {
                break;
            }
            if n == 39 {
                bail!("Codex tools missing: {state}")
            }
            sleep(Duration::from_millis(200)).await;
        }
        let call = |tool: &str, arguments: Value| {
            json!({
                "threadId":thread_id, "server":"kirika","tool":tool, "arguments":arguments
            })
        };
        let args = json!({"text":"All twelve tests passed.","event_id":"codex-1"});
        let speak = call("speak", args);
        let reply = rpc(&mut child, &mut lines, 50, "mcpServer/tool/call", speak).await?;
        let job = reply["structuredContent"].clone();
        ensure!(job["id"].is_string(), "Codex speak failed: {reply}");
        let status = call("speech_status", json!({"id":job["id"]}));
        let check = rpc(&mut child, &mut lines, 51, "mcpServer/tool/call", status).await?;
        ensure!(check["structuredContent"]["id"] == job["id"]);
        drop(child.stdin.take());
        if timeout(Duration::from_secs(3), child.wait()).await.is_err() {
            child.kill().await?;
        }
        Ok(job)
    }

    async fn claude(&self) -> Result<Value> {
        let bin = env::var("KIRIKA_TEST_CLAUDE")?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let app = Router::new().route("/v1/messages", post(scripted));
        let mock = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let entry = json!({
            "type":"stdio","command":BIN,"args":["mcp","--port",self.port],
            "env":{"XDG_CONFIG_HOME":self.home.join(".config")}
        });
        let cfg = json!({"mcpServers":{"kirika":entry}});
        let base = || {
            let mut c = self.app(&bin);
            c.env("ANTHROPIC_BASE_URL", &url)
                .env("ANTHROPIC_API_KEY", "dummy-local-only");
            c
        };
        let add = base()
            .args([
                "mcp",
                "add",
                "--transport",
                "stdio",
                "kirika",
                "--",
                BIN,
                "mcp",
                "--port",
                &self.port,
            ])
            .status()
            .await?;
        ensure!(add.success());
        let result = base()
            .args([
                "--bare",
                "--strict-mcp-config",
                "--mcp-config",
                &cfg.to_string(),
                "--no-session-persistence",
                "--tools",
                "",
                "--allowedTools",
                "mcp__kirika__speak",
                "mcp__kirika__speech_status",
                "--permission-mode",
                "dontAsk",
                "--max-turns",
                "3",
                "--verbose",
                "--output-format",
                "stream-json",
                "-p",
                "Use the Kirika speak tool once.",
            ])
            .output()
            .await?;
        mock.abort();
        ensure!(
            result.status.success(),
            "Claude Code failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        for line in String::from_utf8(result.stdout)?.lines() {
            let message: Value = serde_json::from_str(line)?;
            if message["type"] == "user"
                && let Some(content) = message.pointer("/message/content/0/content")
                && let Some(text) = content.as_str().or_else(|| content[0]["text"].as_str())
                && let Ok(job) = serde_json::from_str::<Value>(text)
                && job["id"].is_string()
            {
                return Ok(job);
            }
        }
        bail!("Claude Code did not return a Kirika receipt")
    }
}

async fn rpc(
    c: &mut Child,
    l: &mut Lines<BufReader<ChildStdout>>,
    id: u64,
    method: &str,
    params: Value,
) -> Result<Value> {
    c.stdin
        .as_mut()
        .unwrap()
        .write_all(format!("{}\n", json!({"id":id,"method":method,"params":params})).as_bytes())
        .await?;
    while let Some(line) = l.next_line().await? {
        let v: Value = serde_json::from_str(&line)?;
        if v["id"] == id {
            ensure!(v["error"].is_null(), "{method} {}", v["error"]);
            return Ok(v["result"].clone());
        }
    }
    bail!("no reply to {method}")
}

// Return one SSE tool request, then end the turn when Claude Code supplies the result.
async fn scripted(Json(input): Json<Value>) -> ([(&'static str, &'static str); 1], String) {
    let tools = input["tools"]
        .as_array()
        .map(|v| v.iter().map(|i| i["name"].clone()).collect::<Vec<_>>())
        .unwrap_or_default();
    let done = input["messages"].to_string().contains("tool_result");
    eprintln!("Local scripted Claude response, tools {tools:?}, finished {done}");
    let mut buf = String::new();
    let mut event = |v: Value| {
        buf.push_str(&format!(
            "event: {}\ndata: {v}\n\n",
            v["type"].as_str().unwrap()
        ))
    };
    event(
        json!({"type":"message_start","message":{"id":"msg_123","type":"message","model":input["model"],"role":"assistant","content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":10,"output_tokens":1}}}),
    );
    let (block, delta, reason) = if !done && tools.contains(&json!("mcp__kirika__speak")) {
        (
            json!({"type":"tool_use","id":"toolu_123","name":"mcp__kirika__speak","input":{}}),
            json!({"type":"input_json_delta","partial_json":json!({"text":"テストが12件すべて成功しました。","event_id":"claude-1"}).to_string()}),
            "tool_use",
        )
    } else {
        (
            json!({"type":"text","text":""}),
            json!({"type":"text_delta","text":"done"}),
            "end_turn",
        )
    };
    event(json!({"type":"content_block_start","index":0,"content_block":block}));
    event(json!({"type":"content_block_delta","index":0,"delta":delta}));
    event(json!({"type":"content_block_stop","index":0}));
    event(
        json!({"type":"message_delta","delta":{"stop_reason":reason,"stop_sequence":null},"usage":{"output_tokens":20}}),
    );
    event(json!({"type":"message_stop"}));
    ([("content-type", "text/event-stream")], buf)
}

fn workers(server: &Child) -> Result<Vec<String>> {
    let pid = server.id().context("server exited")?;
    let list = fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"))?;
    Ok(list
        .split_whitespace()
        .filter(|p| {
            fs::read_to_string(format!("/proc/{p}/comm"))
                .is_ok_and(|v| v.trim() == "audiocpp_server")
        })
        .map(str::to_owned)
        .collect())
}

#[tokio::test]
#[ignore = "requires both client paths, desktop PipeWire, loopback and an initialized GPU"]
async fn http_codex_and_claude_share_one_worker() -> Result<()> {
    let _gpu = GPU.lock().await;
    let installed = config_root().join("kirika");
    let lock = fs::File::open(installed.join("worker.lock"))?;
    lock.try_lock()
        .context("stop the resident service before this test")?;
    let tmp = tempfile::tempdir()?;
    let home = tmp.path();
    let cfg = home.join(".config");
    let output = home.join("recordings");
    fs::create_dir_all(cfg.join("kirika"))?;
    fs::create_dir(home.join(".codex"))?;
    fs::copy(
        installed.join("config.toml"),
        cfg.join("kirika/config.toml"),
    )?;
    let (mut server, port) = listen(
        kirika(&cfg)
            .env("XDG_STATE_HOME", home.join("state"))
            .args(["serve", "--backend", "auto", "--isolated-dir"])
            .arg(&output),
    )
    .await?;
    let test = async {
        ready(&mut server, &cfg, &port).await?;
        let initial = workers(&server)?;
        ensure!(initial.len() == 1);
        let host = Host {
            home: home.to_owned(),
            port: port.clone(),
        };
        let direct = cli(
            &cfg,
            &port,
            &[
                "speak",
                "--http",
                "--event-id",
                "http-1",
                "API のビルドが完了しました。",
            ],
        )
        .await?;
        let jobs = [direct, host.codex().await?, host.claude().await?];
        for job in &jobs {
            ensure!(job["replayed"] == false);
            let id = job["id"].as_str().context("missing job ID")?;
            loop {
                let state = cli(&cfg, &port, &["status", id]).await?;
                ensure!(state["state"] != "failed", "{state}");
                if state["state"] == "played" {
                    eprintln!("{state}");
                    ensure!(
                        state["pipewire_xruns"] == 0
                            && output.join(format!("{id}-1.wav")).is_file()
                    );
                    break;
                }
                sleep(Duration::from_millis(100)).await;
            }
        }
        ensure!(workers(&server)? == initial);
        ensure!(fs::read_dir(output)?.count() == jobs.len());
        Ok::<_, anyhow::Error>(())
    };
    let result = timeout(Duration::from_secs(180), test).await;
    stop(server).await?;
    result?
}
