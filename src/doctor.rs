//! Read-only diagnostics for the effective HTTP route and the desktop setup.
use crate::{Cli, Client, process, protocol::Playback, token};
use anyhow::{Context, Result, ensure};
use clap::Args;
use serde::Serialize;
use serde_json::{Value, json};
use std::{process::Stdio, time::Duration};
use tokio::time::timeout;

#[derive(Args)]
pub struct Options {
    /// Emit structured check results.
    #[arg(long)]
    json: bool,
    /// Check the HTTP destination and its requested playback route.
    #[arg(long, alias = "remote", conflicts_with_all = ["local_only", "headless"])]
    remote_only: bool,
    /// Check the desktop setup without contacting the HTTP service.
    #[arg(long, alias = "local")]
    local_only: bool,
    /// Skip the desktop sink check when diagnosing a headless server.
    #[arg(long)]
    headless: bool,
}

#[derive(Serialize)]
struct Check {
    check: &'static str,
    status: &'static str,
    message: String,
    #[serde(skip_serializing_if = "Value::is_null")]
    details: Value,
}

#[derive(Default, Serialize)]
struct Report {
    checks: Vec<Check>,
}

impl Report {
    fn add(&mut self, check: &'static str, status: &'static str, message: impl Into<String>) {
        self.checks.push(Check {
            check,
            status,
            message: message.into(),
            details: Value::Null,
        });
    }

    fn record(&mut self, check: &'static str, result: Result<String>) {
        match result {
            Ok(message) => self.add(check, "ok", message),
            Err(error) => self.add(check, "failed", format!("{error:#}")),
        }
    }

    fn print(self, json: bool) -> Result<()> {
        let ok = self.checks.iter().all(|check| check.status != "failed");
        if json {
            println!("{}", json!({"ok": ok, "checks": self.checks}));
        } else {
            for check in self.checks {
                println!(
                    "{} [{}] {}",
                    check.check,
                    check.status,
                    check.message.escape_debug()
                );
            }
        }
        ensure!(ok, "Kirika diagnostics failed");
        Ok(())
    }
}

pub async fn run(opts: &Options, cli: &Cli) -> Result<()> {
    let mut report = Report::default();
    if !opts.local_only {
        remote(cli, &mut report).await;
    }
    if !opts.remote_only && (cfg!(feature = "server") || opts.local_only || opts.headless) {
        #[cfg(feature = "server")]
        desktop(
            |path| crate::Config::load_unvalidated(path, cli),
            opts.headless,
            &mut report,
        )
        .await;
        #[cfg(not(feature = "server"))]
        report.add(
            "desktop",
            "failed",
            "Use the server build to verify the desktop setup",
        );
    }
    report.print(opts.json)
}

async fn remote(cli: &Cli, report: &mut Report) {
    let client = match Client::new(
        cli.server.as_deref(),
        cli.port,
        cli.token_file.as_deref(),
        cli.playback,
    ) {
        Ok(client) => client,
        Err(error) => {
            report.record("http_target", Err(error));
            return;
        }
    };
    report.checks.push(Check {
        check: "http_target",
        status: "ok",
        message: format!("{} with {} playback", client.base, client.playback.name()),
        details: json!({"url":client.base.as_str(), "playback":client.playback}),
    });
    match token::read_file(&client.token_file) {
        Ok(secret) => {
            report.add(
                "http_token",
                "ok",
                "The credential file is readable and has a valid format",
            );
            match readiness(&client, &secret).await {
                Ok(check) => report.checks.push(check),
                Err(error) => report.record("http_readiness", Err(error)),
            }
        }
        Err(error) => {
            report.record("http_token", Err(error));
            report.add(
                "http_readiness",
                "skipped",
                "Supply a valid private token file",
            );
        }
    }
    if matches!(client.playback, Playback::Client | Playback::Both) {
        pipewire("client_pipewire", report).await;
    }
}

async fn readiness(client: &Client, secret: &str) -> Result<Check> {
    let mut reply = client
        .http
        .get(client.base.join("ready")?)
        .bearer_auth(secret)
        .send()
        .await
        .context("Cannot reach the readiness endpoint. Check the URL and whether kirika serve is running")?;
    let status = reply.status();
    ensure!(
        status != reqwest::StatusCode::UNAUTHORIZED,
        "The server rejected the credential. Check --token-file"
    );
    ensure!(
        matches!(
            status,
            reqwest::StatusCode::OK | reqwest::StatusCode::SERVICE_UNAVAILABLE
        ),
        "Unexpected HTTP {status} from /ready. Check the URL and server version"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = reply.chunk().await.context("Read the /ready response")? {
        ensure!(
            bytes.len() + chunk.len() <= 64 * 1024,
            "Oversized /ready response"
        );
        bytes.extend_from_slice(&chunk);
    }
    let ready: Value = serde_json::from_slice(&bytes).context("Invalid /ready response")?;
    Ok(readiness_check(
        &ready,
        status.is_success(),
        client.playback,
    ))
}

fn readiness_check(ready: &Value, http_ok: bool, playback: Playback) -> Check {
    let destinations: serde_json::Map<String, Value> =
        [Playback::Server, Playback::Client, Playback::Both]
            .into_iter()
            .map(|route| (route.name().into(), json!(route.available(ready, http_ok))))
            .collect();
    let playback = playback.name();
    let is_ready = destinations
        .get(playback)
        .is_some_and(|value| value == true);
    let states: serde_json::Map<String, Value> = ["model", "voice", "fallback_cache", "audio"]
        .into_iter()
        .map(|key| {
            let state = ready[key]
                .as_str()
                .filter(|v| {
                    matches!(
                        *v,
                        "ready" | "warming" | "unavailable" | "disabled" | "simulated" | "idle"
                    )
                })
                .unwrap_or("unknown");
            (key.into(), json!(state))
        })
        .collect();
    let routes = destinations
        .iter()
        .filter(|(_, ready)| **ready == true)
        .map(|(route, _)| route.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let message = if is_ready {
        format!("{playback} playback available. Ready destinations: {routes}")
    } else {
        let states = states
            .iter()
            .map(|(name, state)| format!("{name}={}", state.as_str().unwrap()))
            .collect::<Vec<_>>()
            .join(", ");
        format!("{playback} playback unavailable ({states}). Check /ready and the server logs")
    };
    Check {
        check: "http_readiness",
        status: if is_ready { "ok" } else { "failed" },
        message,
        details: json!({"destinations":destinations, "states":states}),
    }
}

#[test]
fn readiness_respects_the_requested_destination_and_redacts_extra_fields() {
    let mut ready = json!({
        "ready":false, "audio":"unavailable", "model":"ready", "voice":"ready",
        "fallback_cache":"ready", "extra":"private data"
    });
    let check = readiness_check(&ready, false, Playback::Client);
    assert_eq!(check.status, "ok");
    assert!(!json!(check).to_string().contains("private data"));
    assert_eq!(
        readiness_check(&ready, false, Playback::Both).status,
        "failed"
    );
    ready["audio"] = json!("disabled");
    ready["model"] = json!("idle");
    ready["ready"] = json!(true);
    assert_eq!(
        readiness_check(&ready, true, Playback::Server).status,
        "failed"
    );
    assert_eq!(readiness_check(&ready, true, Playback::Client).status, "ok");
    ready["destinations"] = json!({"client":false});
    assert_eq!(
        readiness_check(&ready, true, Playback::Client).status,
        "failed"
    );
}

async fn pipewire_command_ok(program: &str, args: &[&str]) -> bool {
    matches!(
        timeout(
            Duration::from_secs(2),
            process::pipewire_child(program)
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status(),
        ).await,
        Ok(Ok(status)) if status.success()
    )
}

async fn pipewire(check: &'static str, report: &mut Report) {
    let (player, sink) = tokio::join!(
        pipewire_command_ok("pw-play", &["--version"]),
        pipewire_command_ok("wpctl", &["inspect", "@DEFAULT_AUDIO_SINK@"]),
    );
    let result = (|| {
        ensure!(player, "Cannot run pw-play. Install the PipeWire utilities");
        ensure!(
            sink,
            "wpctl cannot inspect the default sink. Check WirePlumber and the current user session"
        );
        Ok("pw-play and the default PipeWire sink are available".into())
    })();
    report.record(check, result);
}

#[cfg(feature = "server")]
pub(crate) async fn candidate(cfg: &crate::Config, headless: bool) -> Result<()> {
    let mut report = Report::default();
    desktop(|_| Ok(cfg.clone()), headless, &mut report).await;
    report.print(false)
}

#[cfg(feature = "server")]
async fn desktop(
    load: impl FnOnce(&std::path::Path) -> Result<crate::Config>,
    headless: bool,
    report: &mut Report,
) {
    use crate::{backend::Runtime, cache::Cache, delivery::Delivery, xdg};

    let config = (|| {
        let dir = xdg("XDG_CONFIG_HOME", ".config")?;
        report.record(
            "desktop_token",
            token::read_file(&token::default_path(&dir))
                .map(|_| "The desktop credential file is readable and has a valid format".into()),
        );
        report.record(
            "notifications_config",
            Delivery::load(&dir).map(|_| {
                format!(
                    "Delivery settings valid ({})",
                    dir.join("notifications.toml").display()
                )
            }),
        );
        let path = dir.join("config.toml");
        let cfg = load(&path)?;
        Ok((cfg, path))
    })();
    match config {
        Ok((cfg, path)) => {
            report.add(
                "desktop_config",
                "ok",
                format!("Validated settings for {}", path.display()),
            );
            let model = model_file(&cfg.model).and_then(|msg| {
                cfg.model_family.check(&cfg.model)?;
                Ok(format!("{} • {msg}", cfg.model_family.spec().id))
            });
            let voice = match cfg.model_family {
                crate::Family::Qwen if let Some(speaker) = &cfg.qwen_speaker => {
                    Ok(format!("Qwen3 packaged speaker {speaker}"))
                }
                crate::Family::Higgs | crate::Family::Qwen => {
                    inspect_reference(&cfg.voice_dir, false).map(|reference| {
                        format!(
                            "{:.2}s reference at {}",
                            reference.seconds,
                            cfg.voice_dir.display()
                        )
                    })
                }
                crate::Family::Kokoro => crate::voices::kokoro_language(&cfg.kokoro_voice)
                    .map(|lang| format!("Built-in {} ({lang})", cfg.kokoro_voice)),
            };
            let check_cache = model.is_ok() && voice.is_ok();
            report.record("model", model);
            report.record("default_voice", voice);
            if !cfg.languages.is_empty() {
                report.record(
                    "speech_languages",
                    cfg.check_language_resources()
                        .map(|()| cfg.languages.join(", ")),
                );
            }
            if check_cache {
                report.record("fallback_cache", (|| {
                    ensure!(Cache::complete(&cfg)?, "Missing or invalid fallback audio for this model and voice. Run kirika init to rebuild it");
                    Ok("All fallback audio is present and valid".into())
                })());
            } else {
                report.add(
                    "fallback_cache",
                    "skipped",
                    "Fix the model and default voice checks first",
                );
            }
            let runtime = async {
                ensure!(
                    cfg.device
                        .as_deref()
                        .is_none_or(|device| !device.trim().is_empty()),
                    "Empty device selector. Set a GPU name, PCI address or --device auto"
                );
                let runtime = Runtime::resolve(&cfg).await?;
                Ok(format!(
                    "Requested {:?}, using {} device {} ({})",
                    cfg.backend,
                    runtime.backend.name(),
                    runtime.device.index,
                    runtime.device.description
                ))
            };
            let cpu = matches!(
                cfg.backend
                    .effective(cfg.model_family, cfg.device.as_deref()),
                Ok(crate::backend::Mode::Cpu)
            );
            report.record(if cpu { "worker_cpu" } else { "worker_gpu" }, runtime.await);
        }
        Err(error) => {
            report.record("desktop_config", Err(error));
            for check in ["model", "default_voice", "fallback_cache", "worker_gpu"] {
                report.add(
                    check,
                    "skipped",
                    "Fix the desktop configuration check first",
                );
            }
        }
    }
    if headless {
        report.add("desktop_pipewire", "skipped", "Headless desktop");
    } else {
        pipewire("desktop_pipewire", report).await;
    }
}

#[cfg(feature = "server")]
pub(crate) fn model_file(path: &std::path::Path) -> Result<String> {
    use std::{fs::OpenOptions, io::Read, os::unix::fs::OpenOptionsExt};
    let check = || -> Result<()> {
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file() && metadata.len() > 24,
            "Expected a regular GGUF model file"
        );
        let mut magic = [0; 4];
        file.read_exact(&mut magic)?;
        ensure!(&magic == b"GGUF", "Invalid GGUF header");
        Ok(())
    };
    check().with_context(|| {
        format!(
            "Check {} or run kirika init --model with a valid GGUF",
            path.display()
        )
    })?;
    Ok(format!("Readable GGUF at {}", path.display()))
}

#[cfg(feature = "server")]
#[derive(Args)]
pub struct Inspect {
    /// Installed voice name. Omit for the configured default.
    #[arg(value_parser = crate::speech::voice_name)]
    name: Option<String>,
    /// Show the reference details, transcripts and import metadata as JSON.
    #[arg(long)]
    json: bool,
    /// Play the reference locally through PipeWire.
    #[arg(long)]
    preview: bool,
    /// Select an expressive reference for preview. Defaults to the base reference.
    #[arg(long, requires = "preview", value_parser = clap::builder::PossibleValuesParser::new(crate::voices::EMOTIONS.iter().copied()))]
    emotion: Option<String>,
}

#[cfg(feature = "server")]
#[derive(Args)]
pub struct Preview {
    #[arg(value_parser = crate::speech::voice_name)]
    name: Option<String>,
    #[arg(long, value_parser = clap::builder::PossibleValuesParser::new(crate::voices::EMOTIONS.iter().copied()))]
    emotion: Option<String>,
}

#[cfg(feature = "server")]
impl From<Preview> for Inspect {
    fn from(opts: Preview) -> Self {
        Self {
            name: opts.name,
            emotion: opts.emotion,
            preview: true,
            json: false,
        }
    }
}

#[cfg(feature = "server")]
mod files {
    use super::*;
    use crate::{audio, validate_text};
    use std::{
        fs::{File, OpenOptions},
        io::{BufReader, Read},
        os::unix::fs::OpenOptionsExt,
        path::Path,
    };

    pub fn bounded_file(path: &Path, limit: u64) -> Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .with_context(|| format!("Open {}", path.display()))?;
        let stat = file.metadata()?;
        ensure!(
            stat.is_file() && stat.len() <= limit,
            "Expected a regular file no larger than {limit} bytes at {}",
            path.display()
        );
        Ok(file)
    }

    pub fn read_text(path: &Path, limit: u64) -> Result<String> {
        let mut text = String::new();
        bounded_file(path, limit)?
            .take(limit + 1)
            .read_to_string(&mut text)
            .with_context(|| format!("Read UTF-8 text from {}", path.display()))?;
        ensure!(
            text.len() as u64 <= limit,
            "Text exceeds {limit} bytes at {}",
            path.display()
        );
        Ok(text)
    }

    #[derive(Serialize)]
    pub struct Reference {
        wav: String,
        pub seconds: f64,
        pub transcript: String,
        #[serde(skip)]
        pub pcm: Vec<u8>,
    }

    pub fn inspect_reference(dir: &Path, retain_audio: bool) -> Result<Reference> {
        let wav = dir.join("reference.wav");
        let transcript = read_text(&dir.join("reference.txt"), 64 * 1024)?;
        validate_text(&transcript).context("Invalid reference transcript")?;

        let limit = 2 * 60 * u64::from(audio::RATE) + 4096;
        let mut reader = hound::WavReader::new(BufReader::new(bounded_file(&wav, limit)?))
            .with_context(|| format!("Read WAV at {}", wav.display()))?;
        let spec = reader.spec();
        ensure!(
            spec.sample_format == hound::SampleFormat::Int
                && spec.sample_rate == audio::RATE
                && spec.channels == 1
                && spec.bits_per_sample == 16,
            "Expected 24 kHz mono PCM16 WAV"
        );
        let frames = reader.duration();
        ensure!(
            (audio::RATE..=audio::RATE * 60).contains(&frames),
            "Reference must be 1–60 seconds"
        );
        let mut peak = 0;
        let mut pcm = Vec::new();
        for sample in reader.samples::<i16>() {
            let sample = sample.context("Read PCM samples")?;
            peak = peak.max(sample.unsigned_abs());
            if retain_audio {
                pcm.extend_from_slice(&sample.to_le_bytes());
            }
        }
        ensure!(peak >= audio::THRESHOLD, "Silent reference");
        Ok(Reference {
            wav: wav.display().to_string(),
            seconds: f64::from(frames) / f64::from(audio::RATE),
            transcript: transcript.trim().into(),
            pcm,
        })
    }
}

#[cfg(feature = "server")]
use files::inspect_reference;

#[cfg(feature = "server")]
fn voice_directory(name: Option<&str>) -> Result<std::path::PathBuf> {
    use crate::xdg;
    use std::path::PathBuf;

    if let Some(name) = name {
        return crate::voices::installed(name);
    }
    #[derive(serde::Deserialize)]
    struct DefaultVoice {
        voice_dir: PathBuf,
    }
    let config = xdg("XDG_CONFIG_HOME", ".config")?.join("config.toml");
    let text = files::read_text(&config, 64 * 1024)
        .context("Set up a default with kirika init or specify an installed voice name")?;
    let config: DefaultVoice =
        toml::from_str(&text).context("Read the configured default voice")?;
    Ok(config.voice_dir)
}

#[cfg(feature = "server")]
fn present_reference(
    label: &str,
    result: &Result<files::Reference>,
    json: bool,
) -> serde_json::Value {
    match result {
        Ok(reference) => {
            if !json {
                println!(
                    "{label}  {:.2} s  {:?}",
                    reference.seconds, reference.transcript
                );
            }
            serde_json::json!({"ok": true, "reference": reference})
        }
        Err(error) => {
            if !json {
                println!("{label}  {}", format!("{error:#}").escape_debug());
            }
            serde_json::json!({"ok": false, "error": format!("{error:#}")})
        }
    }
}

#[cfg(feature = "server")]
pub async fn inspect(opts: Inspect) -> Result<()> {
    use crate::{playback::Player, voices::EMOTIONS};
    use serde_json::{Map, Value, json};
    use std::io::ErrorKind;

    let config = crate::xdg("XDG_CONFIG_HOME", ".config")?.join("config.toml");
    let saved = files::read_text(&config, 64 * 1024)
        .ok()
        .and_then(|text| toml::from_str::<crate::Config>(&text).ok());
    if let Some(cfg) = &saved
        && let Some(speaker) = &cfg.qwen_speaker
        && opts.name.as_ref().is_none_or(|n| n == speaker)
        && !opts.preview
    {
        if opts.json {
            println!(
                "{}",
                json!({"voice":speaker,"model_family":"qwen3-tts","packaged":true})
            );
        } else {
            println!("Qwen3 packaged speaker {}", speaker.escape_debug());
        }
        return Ok(());
    }
    if let Some(cfg) = &saved
        && cfg.model_family == crate::Family::Kokoro
        && opts
            .name
            .as_deref()
            .is_none_or(|name| crate::voices::kokoro_language(name).is_ok())
    {
        let name = opts.name.as_deref().unwrap_or(&cfg.kokoro_voice);
        let lang = crate::voices::kokoro_language(name)?;
        let issue = if lang == "ja" {
            crate::voices::japanese_error(cfg)?
        } else {
            None
        };
        ensure!(
            !opts.preview,
            "Kokoro voices have no reference recording. Use kirika speak --voice {name} with sample text."
        );
        if opts.json {
            println!(
                "{}",
                json!({"voice":name,"language":lang,"model_family":"kokoro","built_in":true,"available":issue.is_none(),"reason":issue.map(|e| e.detail())})
            );
        } else {
            println!("Kokoro built-in voice {name} ({lang})");
            if let Some(reason) = issue {
                println!("Unavailable. {}", reason.detail());
            }
        }
        return Ok(());
    }
    let dir = voice_directory(
        opts.name
            .as_deref()
            .or_else(|| saved.as_ref()?.qwen_speaker.as_deref()),
    )?;
    if !opts.json {
        println!("Voice {}", dir.display().to_string().escape_debug());
    }
    let base = inspect_reference(&dir, opts.preview && opts.emotion.is_none());
    let mut references = Map::new();
    let mut valid = base.is_ok();
    references.insert("base".into(), present_reference("base", &base, opts.json));
    let mut preview = if opts.preview && opts.emotion.is_none() {
        Some(base)
    } else {
        None
    };

    let emotions = dir.join("emotions");
    let mut variants = || -> Result<()> {
        for &label in EMOTIONS {
            let path = emotions.join(label);
            let selected = opts.emotion.as_deref() == Some(label);
            let result = match path.symlink_metadata() {
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => Err(error).with_context(|| format!("Read {}", path.display())),
                Ok(stat) if stat.is_dir() => inspect_reference(&path, selected),
                Ok(_) => Err(anyhow::anyhow!(
                    "Expected a regular directory at {}",
                    path.display()
                )),
            };
            valid &= result.is_ok();
            references.insert(label.into(), present_reference(label, &result, opts.json));
            if selected {
                preview = Some(result);
            }
        }
        Ok(())
    };
    let variant_result = match emotions.symlink_metadata() {
        Ok(stat) if stat.is_dir() => variants(),
        Ok(_) => Err(anyhow::anyhow!(
            "Expected a regular directory at {}",
            emotions.display()
        )),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("Read {}", emotions.display())),
    };
    if let Err(error) = variant_result {
        valid = false;
        if !opts.json {
            println!("emotions  {}", format!("{error:#}").escape_debug());
        }
        references.insert("emotions_error".into(), json!(format!("{error:#}")));
    }

    let path = dir.join("metadata.json");
    let metadata = match path.symlink_metadata() {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Value::Null),
        _ => (|| {
            let text = files::read_text(&path, 64 * 1024)?;
            let metadata: Value = serde_json::from_str(&text).context("Invalid import metadata")?;
            ensure!(
                metadata["selected"].is_object(),
                "Expected reference selections in import metadata"
            );
            Ok(metadata)
        })(),
    };
    let (metadata, metadata_error) = match metadata {
        Ok(value) => (value, None),
        Err(error) => {
            valid = false;
            (Value::Null, Some(format!("{error:#}")))
        }
    };

    let playback = async {
        if let Some(label) = opts
            .preview
            .then(|| opts.emotion.as_deref().unwrap_or("base"))
        {
            let reference =
                preview.with_context(|| format!("No {label} reference is installed"))??;
            let mut player = Player::new(None);
            player.push(&reference.pcm)?;
            player.finish().await?;
        }
        Ok(())
    };
    let preview_result: Result<()> = playback.await;
    if opts.json {
        println!(
            "{}",
            json!({
                "ok": valid && preview_result.is_ok(),
                "directory": dir.display().to_string(),
                "references": references,
                "metadata": metadata,
                "metadata_error": metadata_error,
                "preview_error": preview_result.as_ref().err().map(|e| format!("{e:#}"))
            })
        );
    } else if let Some(error) = metadata_error {
        println!("metadata  {}", error.escape_debug());
    } else if let Some(selected) = metadata["selected"].as_object() {
        for (label, scores) in selected {
            println!(
                "import {}  language={}  emotion_score={}  unknown_score={}  text_score={}",
                label.escape_debug(),
                scores["language"],
                scores["emotion_score"],
                scores["unknown_score"],
                scores["text_score"],
            );
        }
    }

    preview_result?;
    ensure!(valid, "Voice inspection found invalid files");
    Ok(())
}
