use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::process::Stdio;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdout, Command},
};

pub struct Adapter {
    process: Child,
    replies: Lines<BufReader<ChildStdout>>,
    seq: u64,
}

impl Adapter {
    pub async fn launch(command: &mut Command, version: &str) -> Result<Self> {
        let mut process = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let replies = BufReader::new(process.stdout.take().unwrap()).lines();
        let mut adapter = Self {
            process,
            replies,
            seq: 0,
        };
        let reply = adapter
            .rpc(
                "initialize",
                json!({
                    "protocolVersion":version, "clientInfo":{"name":"kirika-test","version":"1"},
                    "capabilities":{}
                }),
            )
            .await?;
        assert_eq!(reply["result"]["protocolVersion"], version);
        assert_eq!(reply["result"]["serverInfo"]["name"], "kirika");
        assert!(reply["result"]["capabilities"]["tools"].is_object());
        adapter
            .send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .await?;
        Ok(adapter)
    }

    async fn send(&mut self, message: Value) -> Result<()> {
        let line = format!("{message}\n");
        self.process
            .stdin
            .as_mut()
            .unwrap()
            .write_all(line.as_bytes())
            .await?;
        Ok(())
    }

    pub async fn rpc(&mut self, method: &str, params: Value) -> Result<Value> {
        self.seq += 1;
        self.send(json!({"jsonrpc":"2.0","id":self.seq,"method":method,"params":params}))
            .await?;
        let line = self
            .replies
            .next_line()
            .await?
            .context("adapter closed stdout")?;
        let reply: Value = serde_json::from_str(&line)?;
        assert_eq!(reply["id"], self.seq);
        assert_eq!(reply["jsonrpc"], "2.0");
        Ok(reply)
    }

    pub async fn call(&mut self, name: &str, args: Value, error: bool) -> Result<Value> {
        let reply = self
            .rpc("tools/call", json!({"name":name,"arguments":args}))
            .await?;
        let result = &reply["result"];
        assert_eq!(result["isError"], error, "{reply}");
        let content: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap())?;
        assert_eq!(content, result["structuredContent"]);
        Ok(content)
    }

    pub async fn close(mut self) -> Result<()> {
        drop(self.process.stdin.take());
        ensure!(self.process.wait().await?.success());
        assert!(self.replies.next_line().await?.is_none());
        Ok(())
    }
}
