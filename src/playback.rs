use crate::audio::{BYTES_PER_MS, PREBUFFER_MS, onset};
use crate::process::pipewire_child;
use anyhow::{Context, Result, bail, ensure};
use std::{
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::mpsc::{self, UnboundedReceiver, UnboundedSender},
    task::JoinHandle,
    time::{sleep, timeout},
};

/// Keep backpressure from a real-time player out of inference measurements.
/// The CLI caps each utterance at 60 seconds of mono PCM (2.88 MB).
pub struct Player {
    tx: Option<UnboundedSender<Vec<u8>>>,
    task: JoinHandle<Result<Option<Probe>>>,
}

#[derive(Debug)]
pub struct Probe {
    pub onset_ms: f64,
    pub xruns: u64,
    pub recording: Vec<u8>,
}

impl Drop for Player {
    fn drop(&mut self) {
        // Dropping a JoinHandle alone detaches playback on cancellation.
        self.task.abort();
    }
}

impl Player {
    pub fn new(probe_start: Option<Instant>) -> Self {
        Self::start(probe_start, false)
    }

    pub fn isolated(start: Instant) -> Self {
        Self::start(Some(start), true)
    }

    fn start(probe_start: Option<Instant>, record: bool) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(play(rx, probe_start, record));
        Self { tx: Some(tx), task }
    }

    pub fn push(&mut self, bytes: &[u8]) -> Result<()> {
        self.tx
            .as_ref()
            .unwrap()
            .send(bytes.to_owned())
            .map_err(|_| anyhow::anyhow!("playback stopped early"))
    }

    pub async fn cancel(mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
    }

    pub async fn finish(mut self) -> Result<Option<Probe>> {
        drop(self.tx.take());
        match timeout(crate::protocol::DRAIN_TIMEOUT, &mut self.task).await {
            Ok(result) => result?,
            Err(_) => {
                self.cancel().await;
                bail!("playback timed out")
            }
        }
    }
}

pub async fn sink_present() -> bool {
    let mut inspect = pipewire_child("wpctl");
    inspect
        .args(["inspect", "@DEFAULT_AUDIO_SINK@"])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    matches!(timeout(Duration::from_secs(2),inspect.status()).await,Ok(Ok(status)) if status.success())
}

/// Check the real output route with silence, or a private loopback with cached speech.
pub async fn check(isolated: bool, sample: &[u8]) -> Result<()> {
    timeout(Duration::from_secs(6), async {
        if isolated {
            let mut player = Player::new(Some(Instant::now()));
            player.push(sample)?;
            player.finish().await?;
        } else {
            ensure!(sink_present().await, "missing default PipeWire sink");
            let mut player = Player::new(None);
            player.push(&[0; PREBUFFER_MS * BYTES_PER_MS])?;
            player.finish().await?;
        }
        Ok(())
    })
    .await
    .context("audio check timed out")?
}

fn stream(program: &str, name: Option<&str>) -> Command {
    let mut cmd = if program == "pw-record" {
        // Avoid a full stdout buffer of extra latency on the monitor path.
        let mut cmd = pipewire_child("stdbuf");
        cmd.args(["-o0", program]);
        cmd
    } else {
        pipewire_child(program)
    };
    cmd.args(crate::protocol::PCM_ARGS);
    if let Some(name) = name {
        // Both endpoints start disconnected. Only link to our own named port.
        cmd.args(["--target", "0", "-P"])
            .arg(format!("{{ node.name = {name} node.autoconnect = false }}"));
    }
    cmd.arg("-");
    cmd
}

async fn link(name: &str) -> Result<()> {
    let output = format!("{name}-out:output_MONO");
    let input = format!("{name}-in:input_MONO");
    for _ in 0..50 {
        let status = pipewire_child("pw-link")
            .args(["-w", &output, &input])
            .stderr(Stdio::null())
            .status()
            .await?;
        if status.success() {
            return Ok(());
        }
        sleep(Duration::from_millis(5)).await;
    }
    bail!("failed to connect isolated PipeWire benchmark ports")
}

async fn play(
    mut rx: UnboundedReceiver<Vec<u8>>,
    probe_start: Option<Instant>,
    record: bool,
) -> Result<Option<Probe>> {
    let mut buffered = Vec::new();
    while buffered.len() < PREBUFFER_MS * BYTES_PER_MS {
        let Some(chunk) = rx.recv().await else { break };
        buffered.extend_from_slice(&chunk);
    }
    ensure!(!buffered.is_empty(), "no audio for playback");
    let name = format!("kirika-{}", std::process::id());
    let mut player = stream(
        "pw-play",
        probe_start.map(|_| format!("{name}-out")).as_deref(),
    )
    .stdin(Stdio::piped())
    .spawn()
    .context("start pw-play")?;
    let mut pipe = player.stdin.take().unwrap();
    let playback = async {
        pipe.write_all(&buffered).await?;
        while let Some(chunk) = rx.recv().await {
            pipe.write_all(&chunk).await?;
        }
        drop(pipe);
        let status = player.wait().await?;
        ensure!(status.success(), "pw-play exited with {status}");
        Ok::<_, anyhow::Error>(())
    };
    let Some(start) = probe_start else {
        playback.await?;
        return Ok(None);
    };
    let mut rec = stream("pw-record", Some(&format!("{name}-in")))
        .stdout(Stdio::piped())
        .spawn()
        .context("start isolated PipeWire monitor")?;
    // Only retain the xrun counter of this process's output stream.
    let mut profiler = pipewire_child("stdbuf")
        .args(["-oL", "pw-profiler", "-J", "-o", "/dev/stdout"])
        .stdout(Stdio::piped())
        .spawn()
        .context("start pw-profiler")?;
    let mut lines = BufReader::new(profiler.stdout.take().unwrap()).lines();
    let output = format!("{name}-out");
    let mut xruns = None;
    timeout(Duration::from_secs(2), link(&name)).await??;
    let mut first = None;
    let mut recording = Vec::new();
    let mut scratch = [0; 960];
    let stdout = rec.stdout.as_mut().unwrap();
    tokio::pin!(playback);
    loop {
        tokio::select! {
            result = &mut playback => { result?; break; }
            line = lines.next_line() => {
                let line = line?.context("pw-profiler closed prematurely")?;
                if line.contains(&output)
                    && let Ok(event) = serde_json::from_str::<serde_json::Value>(line.trim().trim_end_matches(','))
                    && event["name"] == output
                    && let Some(count) = event["xrun_count"].as_u64() {
                    xruns = Some(xruns.unwrap_or(0).max(count));
                }
            }
            n = stdout.read(&mut scratch) => {
                let n = n?;
                ensure!(n > 0, "PipeWire monitor closed prematurely");
                if record {
                    ensure!(recording.len() + n <= 70_000 * BYTES_PER_MS,"monitor recording too long");
                    recording.extend_from_slice(&scratch[..n]);
                }
                if first.is_none() && onset(&scratch[..n]).is_some() {
                    first = Some(start.elapsed().as_secs_f64() * 1000.);
                }
            }
        }
    }
    rec.kill().await?;
    profiler.kill().await?;
    Ok(Some(Probe {
        onset_ms: first.context("no audible sample reached the PipeWire test port")?,
        xruns: xruns.context("no PipeWire playback counters received")?,
        recording,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "needs a live PipeWire session"]
    async fn isolated_probe() -> Result<()> {
        let mut player = Player::new(Some(Instant::now()));
        let data: Vec<u8> = (0..12000)
            .flat_map(|i| ((i as f64 * 0.1).sin().mul_add(3000., 0.) as i16).to_le_bytes())
            .collect();
        player.push(&data)?;
        let probe = player.finish().await?.unwrap();
        eprintln!("PipeWire {probe:?}");
        assert!(probe.onset_ms > 0. && probe.onset_ms < 500.);
        Ok(())
    }
}
