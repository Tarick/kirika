use crate::{
    Config, Family,
    audio::{self, Clip},
    backend::Runtime,
    process::WorkerDir,
    voices::{Library, Plan},
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{Client, redirect::Policy};
use serde_json::{Value, json};
use std::{
    fs,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    process::Child,
    time::{sleep, timeout},
};

/// Keep engine details and submitted text out of HTTP status and private logs.
#[derive(Debug)]
pub struct Fault(pub &'static str);
impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            "missing_unidic" => f.write_str(crate::queue::Failure::MissingUnidic.detail()),
            "missing_mecab" => f.write_str(crate::queue::Failure::MissingMecab.detail()),
            _ => f.write_str(self.0),
        }
    }
}
impl std::error::Error for Fault {}

pub fn diagnostic(error: &anyhow::Error) -> &'static str {
    if let Some(fault) = error.downcast_ref::<Fault>() {
        return fault.0;
    }
    if let Some(e) = error.downcast_ref::<reqwest::Error>() {
        return if e.is_timeout() {
            "worker_timeout"
        } else {
            "worker_disconnected"
        };
    }
    "invalid_worker_stream"
}

fn worker_error(message: &str) -> Fault {
    let lower = message.to_ascii_lowercase();
    Fault(
        if lower.contains("max_tokens") || lower.contains("token limit") {
            "generation_limit"
        } else if lower.contains("unidic") || lower.contains("kokoro japanese g2p") {
            "missing_unidic"
        } else if lower.contains("mecab") || lower.contains("cannot load japanese dictionary") {
            "missing_mecab"
        } else {
            "worker_rejected"
        },
    )
}

struct WorkerModel<'a> {
    id: &'a str,
    cfg: &'a Config,
    voices: Option<&'a Library>,
}

pub struct Worker {
    model_id: String,
    family: Family,
    kokoro_voice: String,
    process: Child,
    client: Client,
    _dir: WorkerDir,
}

impl Worker {
    pub async fn start(cfg: &Config, runtime: &Runtime, voices: Option<&Library>) -> Result<Self> {
        Self::launch(
            runtime,
            &[WorkerModel {
                id: cfg.model_family.spec().id,
                cfg,
                voices,
            }],
            0,
        )
        .await
    }

    pub async fn registered(
        registry: &crate::registry::Registry,
        runtime: &Runtime,
    ) -> Result<Self> {
        let models = registry
            .models
            .iter()
            // A reference model stays registered after its last voice is deleted.
            .filter(|entry| !entry.list.voices.is_empty())
            .map(|entry| WorkerModel {
                id: &entry.id,
                cfg: &entry.cfg,
                voices: Some(&entry.library),
            })
            .collect::<Vec<_>>();
        let primary = models
            .iter()
            .position(|model| model.id == registry.default_entry().id)
            .context("default model has no voices")?;
        Self::launch(runtime, &models, primary).await
    }

    async fn launch(
        runtime: &Runtime,
        entries: &[WorkerModel<'_>],
        primary: usize,
    ) -> Result<Self> {
        let cfg = entries[primary].cfg;
        let dir = WorkerDir::open()?;
        let socket = dir.path().join("worker.sock");
        let file = dir.path().join("worker.json");
        let models = entries
            .iter()
            .map(|entry| {
                let cfg = entry.cfg;
                let spec = cfg.model_family.spec();
                let mut model = json!({
                    "id":entry.id, "path":cfg.model, "family":spec.worker_family,
                    "task":"tts", "mode":"streaming", "device":runtime.device.index,
                });
                if let Some(speaker) = &cfg.qwen_speaker {
                    model["default_voice_preset"] =
                        json!({"voice_id":speaker.to_ascii_lowercase()});
                } else if matches!(cfg.model_family, Family::Higgs | Family::Qwen)
                    && let Some(voices) = entry.voices
                {
                    model["voice_presets"] = json!(voices.presets);
                    model["default_voice_preset"] = json!(voices.default_voice);
                }
                model
            })
            .collect::<Vec<_>>();
        let settings = json!({
            "host": format!("unix:{}", socket.display()),
            "backend":runtime.backend, "lazy_load":entries.len()>1, "max_loaded_models": cfg.max_loaded_models, "models":models
        });
        fs::write(&file, serde_json::to_vec(&settings)?)?;
        let mut command = runtime.command()?;
        if entries
            .iter()
            .any(|entry| entry.cfg.model_family == Family::Kokoro)
            && std::env::var_os("AUDIOCPP_MECAB_LIBRARY").is_none()
            && let Some(path) = crate::language::private_mecab()
        {
            command.env("AUDIOCPP_MECAB_LIBRARY", path);
        }
        let mut process = command
            .args(["--no-ui", "--config"])
            .arg(file)
            .stdout(Stdio::null())
            .spawn()
            .context("start audiocpp_server")?;
        // Reference-conditioned models can take minutes on a CPU.
        let speech_timeout = if runtime.backend == crate::backend::Backend::Cpu
            && entries
                .iter()
                .any(|entry| entry.cfg.model_family != Family::Kokoro)
        {
            600
        } else {
            120
        };
        let client = Client::builder()
            .unix_socket(socket.clone())
            .redirect(Policy::none())
            .no_proxy()
            .timeout(Duration::from_secs(speech_timeout))
            .build()?;
        timeout(Duration::from_secs(120), async {
            loop {
                if let Some(status) = process.try_wait()? {
                    bail!("worker exited during startup ({status})");
                }
                if socket.exists()
                    && let Ok(response) = client.get("http://localhost/health").send().await
                    && response.status().is_success()
                {
                    let health: Value = response.json().await?;
                    ensure!(
                        health["backend"] == runtime.backend.name(),
                        "worker started with unexpected backend: {health}"
                    );
                    let models: Value = client
                        .get("http://localhost/v1/models")
                        .send()
                        .await?
                        .error_for_status()?
                        .json()
                        .await?;
                    for entry in entries {
                        check_device(
                            &models,
                            runtime.device.index,
                            entry.cfg.model_family,
                            entry.id,
                        )?;
                    }
                    return Ok::<(), anyhow::Error>(());
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .context("worker readiness timed out")??;
        Ok(Self {
            process,
            client,
            model_id: entries[primary].id.into(),
            family: cfg.model_family,
            kokoro_voice: cfg.kokoro_voice.clone(),
            _dir: dir,
        })
    }

    pub fn peak_rss_kib(&self) -> Option<u64> {
        let pid = self.process.id()?;
        let data = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        data.lines()
            .find_map(|line| line.strip_prefix("VmHWM:"))?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    }

    pub async fn warmup(&self) -> Result<()> {
        let (text, message) = match self.family {
            Family::Higgs => ("Ready.", "warm up Higgs"),
            Family::Qwen => (
                "Ready.",
                "warm up Qwen3-TTS (check the reference or packaged speaker)",
            ),
            Family::Kokoro => (
                crate::voices::sample(&self.kokoro_voice)?.1,
                "warm up Kokoro (check the voice and required language data, including eSpeak NG)",
            ),
        };
        // Events::finish checks the generated PCM for a non-silent signal.
        self.synthesize(text, None, Some("en"), 42, |_| Ok(()))
            .await
            .context(message)?;
        Ok(())
    }

    pub async fn check_languages(&self, cfg: &Config) -> Result<()> {
        for code in &cfg.languages {
            let voice = match self.family {
                Family::Kokoro => {
                    let id = cfg.voice_for(code)?;
                    // Warmup already checked the default voice.
                    if id == self.kokoro_voice {
                        continue;
                    }
                    Some(id)
                }
                Family::Higgs if code.starts_with("en-") => continue,
                Family::Higgs | Family::Qwen => None,
            };
            eprintln!("Testing speech for {code}");
            self.synthesize(crate::language::sample(code)?, voice, Some(code), 42, |_| Ok(()))
                .await.with_context(|| format!("Speech test for {code} failed. Check the selected voice and its language resources."))?;
        }
        Ok(())
    }

    pub async fn stop(mut self) -> Result<()> {
        if self.process.try_wait()?.is_none() {
            self.process.kill().await?;
        }
        Ok(())
    }

    pub fn alive(&mut self) -> bool {
        matches!(self.process.try_wait(), Ok(None))
    }

    pub async fn synthesize(
        &self,
        text: &str,
        voice: Option<&str>,
        language: Option<&str>,
        seed: u32,
        output: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<Clip> {
        self.render(Plan::plain(text, voice, language), seed, output)
            .await
    }

    pub async fn render(
        &self,
        plan: Plan<'_>,
        seed: u32,
        output: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<Clip> {
        self.stream(plan, seed, output, None)
            .await?
            .context("missing speech")
    }

    pub fn diagnostic_voice(&self) -> Option<&str> {
        // Cached messages have English scripts even for a non-English default.
        (self.family == Family::Kokoro
            && !matches!(self.kokoro_voice.as_bytes().first(), Some(b'a' | b'b')))
        .then_some("af_heart")
    }

    /// A detail is private until its complete duration has been checked.
    pub async fn detail(&self, text: &str, max_frames: usize) -> Result<Option<Clip>> {
        self.stream(
            Plan::plain(text, self.diagnostic_voice(), Some("en")),
            42,
            |_| Ok(()),
            Some(max_frames),
        )
        .await
    }

    async fn stream(
        &self,
        plan: Plan<'_>,
        seed: u32,
        mut output: impl FnMut(&[u8]) -> Result<()>,
        limit: Option<usize>,
    ) -> Result<Option<Clip>> {
        let Plan {
            model,
            text,
            voice,
            language,
            instruction,
        } = plan;
        let (id, family) = model.unwrap_or((&self.model_id, self.family));
        let mut body = json!({
            "model":id, "input":text, "stream_format":"sse", "response_format":"pcm"
        });
        match family {
            Family::Higgs => {
                body["options"] = json!({"seed":seed,"max_tokens":768,"stream_frames_per_event":8});
                if let Some(name) = voice {
                    body["voice"] = json!(name);
                }
            }
            Family::Qwen => {
                body["options"] = json!({"seed":seed});
                if let Some(instruction) = instruction {
                    body["options"]["instruct"] = json!(instruction);
                }
                if let Some(tag) = language {
                    body["options"]["language"] = json!(
                        crate::language::qwen_code(tag).context("unsupported Qwen language")?
                    );
                }
                if let Some(name) = voice {
                    body["voice"] = json!(name);
                }
            }
            Family::Kokoro => {
                // The voice prefix selects the language in audio.cpp.
                body["voice"] = json!(voice.unwrap_or(&self.kokoro_voice));
            }
        }
        let start = Instant::now();
        let mut response = self
            .client
            .post("http://localhost/v1/audio/speech")
            .json(&body)
            .send()
            .await
            .context("request speech")?;
        if !response.status().is_success() {
            let status = response.status();
            return Err(worker_error(&response.text().await?))
                .with_context(|| format!("worker HTTP {status}"));
        }
        ensure!(
            response
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.starts_with("text/event-stream")),
            "expected audio event stream"
        );
        let mut events = Events::default();
        let mut clip = Clip::default();
        while let Some(chunk) = response.chunk().await? {
            let result = events.feed(&chunk, |bytes| {
                if !within_limit(clip.pcm.len(), bytes.len(), limit)? {
                    return Err(DetailTooLong.into());
                }
                clip.push(bytes, start.elapsed().as_secs_f64() * 1000.)?;
                output(bytes)
            });
            if let Err(error) = result {
                if error.is::<DetailTooLong>() {
                    return Ok(None);
                }
                return Err(error);
            }
        }
        clip.generation_ms = start.elapsed().as_secs_f64() * 1000.;
        events.finish(&clip)?;
        Ok(Some(clip))
    }
}

#[derive(Debug)]
struct DetailTooLong;

impl std::fmt::Display for DetailTooLong {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("error detail exceeds the speaking limit")
    }
}
impl std::error::Error for DetailTooLong {}

fn within_limit(buffered: usize, incoming: usize, limit: Option<usize>) -> Result<bool> {
    ensure!(
        incoming > 0 && incoming.is_multiple_of(2),
        "invalid PCM16 chunk"
    );
    Ok(limit.is_none_or(|frames| (buffered + incoming) / 2 <= frames))
}

fn check_device(models: &Value, index: u32, family: Family, id: &str) -> Result<()> {
    let spec = family.spec();
    let model = models["data"]
        .as_array()
        .and_then(|models| models.iter().find(|m| m["id"] == id))
        .with_context(|| format!("worker did not register {id}"))?;
    ensure!(
        model["family"] == spec.worker_family && model["task"] == "tts",
        "expected {} TTS worker",
        spec.id
    );
    ensure!(
        model["device"] == index,
        "requested device {index}, worker reported {}",
        model["device"]
    );
    Ok(())
}

/// audio.cpp sends one JSON object per data line. HTTP chunks can split any line.
#[derive(Default)]
struct Events {
    partial: Vec<u8>,
    complete: bool,
}

impl Events {
    fn finish(self, clip: &Clip) -> Result<()> {
        ensure!(
            self.complete && self.partial.iter().all(u8::is_ascii_whitespace),
            "worker ended with an incomplete event stream"
        );
        ensure!(audio::onset(&clip.pcm).is_some(), Fault("silent_output"));
        Ok(())
    }

    fn feed(&mut self, data: &[u8], mut emit: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
        for part in data.split_inclusive(|&b| b == b'\n') {
            // A single Kokoro event can contain the full text segment. Bound
            // its base64 payload by the decoded clip limit plus JSON framing.
            const MAX_EVENT: usize = (audio::MAX_MS * audio::BYTES_PER_MS).div_ceil(3) * 4 + 4096;
            ensure!(
                part.len() <= MAX_EVENT - self.partial.len(),
                "worker event too large"
            );
            self.partial.extend_from_slice(part);
            if !part.ends_with(b"\n") {
                continue;
            }
            let line = std::str::from_utf8(&self.partial)?.trim();
            if let Some(json) = line.strip_prefix("data:").map(str::trim)
                && json != "[DONE]"
            {
                let event: Value = serde_json::from_str(json)?;
                match event["type"].as_str() {
                    Some("speech.audio.delta") => {
                        ensure!(!self.complete, "audio after end of stream");
                        let data = event["audio"]
                            .as_str()
                            .context("missing audio in speech event")?;
                        emit(&STANDARD.decode(data)?)?;
                    }
                    Some("speech.audio.done") => {
                        ensure!(!self.complete, "duplicate end of stream");
                        self.complete = true;
                    }
                    Some("error" | "speech.audio.error") => return Err(worker_error(json).into()),
                    _ => bail!("unexpected speech event"),
                }
            }
            self.partial.clear();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_gpu_index_on_the_registered_model() {
        let mut models = json!({"data":[{"id":"other","device":0},{"id":"higgs","device":1,"family":"higgs_audio_tts","task":"tts"}]});
        assert!(check_device(&models, 1, Family::Higgs, "higgs").is_ok());
        assert!(check_device(&models, 0, Family::Higgs, "higgs").is_err());
        assert!(check_device(&json!({"data":[]}), 0, Family::Higgs, "higgs").is_err());
        models["data"][1]["family"] = json!("other");
        assert!(check_device(&models, 1, Family::Higgs, "higgs").is_err());
    }

    #[test]
    fn the_first_excess_frame_rejects_the_entire_detail() -> Result<()> {
        let limit = Some(crate::cache::MAX_FRAMES);
        assert!(within_limit(0, 239_999 * 2, limit)?);
        assert!(within_limit(239_999 * 2, 2, limit)?);
        assert!(!within_limit(240_000 * 2, 2, limit)?);
        assert!(!within_limit(239_999 * 2, 4, limit)?);
        assert!(within_limit(240_000 * 2, 2, None)?);
        assert!(within_limit(0, 1, limit).is_err());
        assert!(within_limit(0, 0, limit).is_err());
        Ok(())
    }

    #[test]
    fn rejects_invalid_audio_or_disconnection_before_and_during_output() {
        let decode = |chunks: &[&str], done: bool| -> Result<()> {
            let mut events = Events::default();
            let mut clip = Clip::default();
            for &audio in chunks {
                let data = json!({"type":"speech.audio.delta","audio":audio});
                events.feed(format!("data: {data}\n").as_bytes(), |pcm| {
                    clip.push(pcm, 0.)
                })?;
            }
            if done {
                events.feed(b"data: {\"type\":\"speech.audio.done\"}\n", |_| Ok(()))?;
            }
            events.finish(&clip)
        };
        for chunks in [&[][..], &["AA=="], &["AAA="], &["!!!!"], &["AQI=", "AQ=="]] {
            assert!(decode(chunks, true).is_err());
        }
        assert!(decode(&[], false).is_err());
        assert!(decode(&["AQI="], false).is_err());
        assert!(decode(&["AQI="], true).is_ok());
    }

    #[test]
    fn accepts_a_long_kokoro_chunk_but_bounds_unterminated_events() -> Result<()> {
        let bytes = vec![1; audio::BYTES_PER_MS * 20000];
        let row = json!({"type":"speech.audio.delta","audio":STANDARD.encode(&bytes)});
        let mut events = Events::default();
        let mut decoded = Vec::new();
        events.feed(format!("data: {row}\n").as_bytes(), |data| {
            decoded.extend_from_slice(data);
            Ok(())
        })?;
        assert_eq!(decoded, bytes);
        assert!(events.feed(&vec![0; 4 * 1024 * 1024], |_| Ok(())).is_err());
        Ok(())
    }

    #[test]
    fn reads_fragmented_and_coalesced_events() -> Result<()> {
        let stream = b"event: speech.audio.delta\r\ndata: {\"type\":\"speech.audio.delta\",\"audio\":\"AQI=\"}\r\n\r\ndata: {\"type\":\"speech.audio.done\"}\n\ndata: [DONE]\n\n";
        for size in [1, 5, stream.len()] {
            let mut events = Events::default();
            let mut pcm = vec![];
            for chunk in stream.chunks(size) {
                events.feed(chunk, |d| {
                    pcm.extend_from_slice(d);
                    Ok(())
                })?;
            }
            assert_eq!(pcm, [1, 2]);
            assert!(events.complete);
        }
        Ok(())
    }

    #[test]
    fn propagates_stream_errors() {
        let mut events = Events::default();
        assert!(
            events
                .feed(b"data: {\"type\":\"error\"}\n", |_| Ok(()))
                .is_err()
        );
        assert!(!events.complete);
    }
}
