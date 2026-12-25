mod catalog;
mod cli;
mod client;
#[cfg(feature = "server")]
mod delivery;
mod doctor;
mod export;
mod mcp;
mod model;
mod paths;
mod process;
mod protocol;
mod setup;
mod speech;
#[cfg(all(test, feature = "server"))]
#[path = "../tests/fixtures/gguf.rs"]
mod test_gguf;
mod token;

#[cfg(feature = "server")]
mod audio;
#[cfg(feature = "server")]
mod backend;
#[cfg(feature = "server")]
mod bench;
#[cfg(feature = "server")]
mod cache;
#[cfg(feature = "server")]
mod demand;
#[cfg(feature = "server")]
mod engine;
#[cfg(feature = "server")]
mod import;
#[cfg(feature = "server")]
mod language;
#[cfg(feature = "server")]
mod live;
#[cfg(feature = "server")]
mod model_qwen;
#[cfg(feature = "server")]
mod playback;
#[cfg(feature = "server")]
mod preparation;
#[cfg(feature = "server")]
mod queue;
#[cfg(feature = "server")]
mod registry;
#[cfg(feature = "server")]
mod service;
#[cfg(feature = "server")]
mod stream;
#[cfg(feature = "server")]
mod training;
#[cfg(feature = "server")]
mod voices;

use anyhow::{Context, Result, bail};
use cli::{Action, Cli, VoiceCommand, parse_cli};
use client::RequestKind;
use paths::xdg;
use std::{fs, os::unix::fs::DirBuilderExt, path::Path};
use tokio::signal::unix::{SignalKind, signal};

#[cfg(feature = "server")]
use {
    anyhow::ensure,
    backend::{Mode, Runtime},
    cli::Inference,
    engine::Worker,
    model::Family,
    serde::{Deserialize, Serialize},
    std::path::PathBuf,
};

#[cfg(feature = "server")]
const SCRIPT: &str = "Good morning. The build has finished and all the tests have passed. You can review the changes whenever you are ready.";

#[cfg(feature = "server")]
#[derive(Clone, Serialize, Deserialize)]
struct Config {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    models: Vec<registry::Registration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_voice: Option<String>,
    #[serde(default = "registry::default_residency")]
    max_loaded_models: std::num::NonZeroUsize,
    model_family: Family,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    qwen_speaker: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    speaker_instructions: bool,
    #[serde(default = "voices::kokoro_default")]
    kokoro_voice: String,
    #[serde(default)]
    languages: Vec<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    kokoro_voices: std::collections::BTreeMap<String, String>,
    engine: Option<PathBuf>,
    cuda_engine: Option<PathBuf>,
    vulkan_engine: Option<PathBuf>,
    model: PathBuf,
    #[serde(default)]
    backend: Mode,
    device: Option<String>,
    voice_dir: PathBuf,
}

fn private_dir(path: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .with_context(|| format!("create {}", path.display()))
}

#[cfg(feature = "server")]
impl Config {
    fn load(path: &Path, inference: &Inference) -> Result<Self> {
        let cfg = Self::read(path, inference, false)?;
        cfg.validate()?;
        Ok(cfg)
    }

    fn fresh(data: &Path) -> Self {
        Self {
            model_family: Family::Higgs,
            models: Vec::new(),
            default_voice: None,
            max_loaded_models: crate::registry::default_residency(),
            qwen_speaker: None,
            speaker_instructions: false,
            kokoro_voice: voices::kokoro_default(),
            languages: Vec::new(),
            kokoro_voices: Default::default(),
            engine: None,
            cuda_engine: None,
            vulkan_engine: None,
            model: PathBuf::new(),
            backend: Mode::Auto,
            device: None,
            voice_dir: data.join("voices/test"),
        }
    }

    fn read(path: &Path, inference: &Inference, create: bool) -> Result<Self> {
        let mut cfg = match fs::read_to_string(path) {
            Ok(s) => toml::from_str(&s).context("read Kirika config")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && create => {
                Self::fresh(&xdg("XDG_DATA_HOME", ".local/share")?)
            }
            Err(e) => return Err(e).context("open Kirika config, run kirika setup first"),
        };
        if let Some(path) = std::env::var_os("KIRIKA_MODEL") {
            cfg.model = std::path::absolute(path)?;
        } else if let Some(dir) = std::env::var_os("KIRIKA_MODELS_DIR")
            && let Some(file) = cfg.model.file_name()
        {
            cfg.model = paths::absolute(Path::new(&dir))?.join(file);
        }
        cfg.apply_backend(inference.backend, inference.device.as_deref())?;
        Ok(cfg)
    }

    fn select_voice(&mut self, voice: &str) -> Result<()> {
        match self.model_family {
            Family::Qwen if self.qwen_speaker.is_some() => {
                if self.qwen_speaker.as_deref() != Some(voice) {
                    ensure!(
                        self.discover_speakers()?.iter().any(|v| v == voice),
                        "unknown Qwen speaker {voice}"
                    );
                    self.qwen_speaker = Some(voice.into());
                }
            }
            Family::Higgs | Family::Qwen => {
                self.voice_dir = voices::installed(voice)?;
                voices::Reference::load(&self.voice_dir)?;
            }
            Family::Kokoro => {
                let code = voices::kokoro_language(voice)?;
                self.languages.retain(|lang| lang != code);
                self.languages.insert(0, code.into());
                self.kokoro_voices.insert(code.into(), voice.into());
                self.kokoro_voice = voice.into();
            }
        }
        Ok(())
    }

    fn apply_backend(&mut self, mode: Option<Mode>, device: Option<&str>) -> Result<()> {
        if let Some(mode) = mode {
            self.backend = mode;
            if mode == Mode::Cpu {
                self.device = None;
            }
        }
        if let Some(name) = device {
            let name = name.trim();
            self.device = (!name.eq_ignore_ascii_case("auto")).then(|| name.to_owned());
        }
        ensure!(
            self.backend != Mode::Cpu || self.device.is_none(),
            "--backend cpu cannot select a GPU with --device"
        );
        Ok(())
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.model.is_file(),
            "missing model, use kirika setup local --configure-only --model <GGUF>"
        );
        ensure!(
            !self.speaker_instructions || self.qwen_speaker.is_some(),
            "speaker_instructions requires a packaged speaker"
        );
        if let Some(name) = &self.qwen_speaker {
            ensure!(
                self.model_family == Family::Qwen && speech::voice_name(name).is_ok(),
                "--speaker requires a Qwen3 CustomVoice model and a valid speaker name"
            );
        }
        self.model_family.check(&self.model)?;
        if self.speaker_instructions {
            model_qwen::check_instructions(&self.model, "custom_voice")?;
        }
        self.check_language_resources()?;
        ensure!(
            self.device.as_deref().is_none_or(|d| !d.trim().is_empty()),
            "empty --device selector"
        );
        Ok(())
    }

    // A named catalog default supersedes voice_dir. The old reference may
    // have been deleted, even if its model is still registered.
    fn uses_catalog_without_reference(&self) -> Result<bool> {
        Ok(self.default_voice.is_some() && !self.voice_dir.try_exists()?)
    }
}

#[cfg(feature = "server")]
fn validate_text(text: &str) -> Result<()> {
    ensure!(
        !text.trim().is_empty()
            && !text.contains("<|")
            && !text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r')),
        "expected non-empty plain text without model control tags"
    );
    Ok(())
}

async fn run(cli: Cli) -> Result<()> {
    let Cli { command, home } = cli;
    let mut home = paths::resolve(home)?;
    if !matches!(command, Action::Setup(_)) {
        paths::select(home.take())?;
    }
    match command {
        Action::Setup(args) => {
            let options = (*args).into();
            setup::choose_home(&options, &mut home)?;
            paths::select(home)?;
            setup::run(options).await
        }
        Action::Completions(cli::Completions { shell }) => {
            setup::completions::print(shell);
            Ok(())
        }
        Action::Paths(output) => setup::show(output.format()),
        Action::Uninstall(opts) => setup::remove(opts),
        Action::Repair => setup::repair().await,
        Action::Update => setup::update(),
        Action::Config(cli::Config { settings, reset }) => client::configure(&settings, reset),
        Action::Doctor(opts) => doctor::run(opts).await,
        #[cfg(feature = "server")]
        Action::Voices(VoiceCommand::Inspect(opts)) => doctor::inspect(opts).await,
        #[cfg(feature = "server")]
        Action::Voices(VoiceCommand::Preview(opts)) => doctor::inspect(opts.into()).await,
        Action::Mcp(cli::Mcp { route, options }) => mcp::run(route.client()?, options).await,
        #[cfg(feature = "server")]
        Action::Shutdown => demand::shutdown().await,
        Action::Queue(cli::List { http, output }) => {
            http.control_client()?
                .display(RequestKind::Queue, output.format())
                .await
        }
        Action::Cancel(cli::Cancel { id, http }) => {
            http.control_client()?.print(RequestKind::Cancel(id)).await
        }
        Action::Stop(http) => http.control_client()?.print(RequestKind::Stop).await,
        Action::Mute(cli::Mute { seconds, http }) => {
            http.control_client()?
                .print(RequestKind::Mute(seconds))
                .await
        }
        Action::Unmute(http) => http.control_client()?.print(RequestKind::Unmute).await,
        Action::Warmup(http) => http.control_client()?.print(RequestKind::Warmup).await,
        Action::Voices(VoiceCommand::List(opts)) => opts.run().await,
        Action::Status(cli::Status { id, http, output }) => {
            http.control_client()?
                .display(RequestKind::Status(id), output.format())
                .await
        }
        Action::Notify(args) => args.run().await,
        #[cfg(feature = "server")]
        Action::Voices(VoiceCommand::Import(cli::Import { name, options })) => {
            let (_dir, _lock) = worker_lock()?;
            import::run(name, options).await
        }
        #[cfg(feature = "server")]
        Action::Voices(VoiceCommand::Create(opts)) => {
            let (_dir, _lock) = worker_lock()?;
            preparation::create(opts).await
        }
        #[cfg(feature = "server")]
        Action::Voices(VoiceCommand::Delete(opts)) => {
            let _lock = (!opts.dry_run).then(worker_lock).transpose()?;
            setup::delete_voice(opts)
        }
        #[cfg(feature = "server")]
        Action::Voices(VoiceCommand::Enrich(opts)) => {
            let (_dir, _lock) = worker_lock()?;
            preparation::enrich(opts).await
        }
        #[cfg(feature = "server")]
        Action::Voices(VoiceCommand::Verify(opts)) => {
            let (_dir, _lock) = worker_lock()?;
            preparation::verify::run(opts).await
        }
        #[cfg(feature = "server")]
        Action::Voices(VoiceCommand::Train(opts)) => {
            let (_dir, _lock) = worker_lock()?;
            training::train(opts).await
        }
        #[cfg(feature = "server")]
        Action::Voices(VoiceCommand::Export(opts)) => {
            let (_dir, _lock) = worker_lock()?;
            training::export(opts).await
        }
        #[cfg(feature = "server")]
        Action::Models(cmd) => registry::run(cmd),
        #[cfg(feature = "server")]
        Action::Serve(opts) => {
            let (dir, _lock) = worker_lock()?;
            service::serve(&dir, opts).await
        }
        #[cfg(feature = "server")]
        Action::Voices(VoiceCommand::Default(opts)) => setup::default_voice(opts).await,
        #[cfg(feature = "server")]
        Action::Bench(cli::Bench { inference, options }) => {
            let (dir, _lock) = worker_lock()?;
            let cfg = Config::load(&dir.join("config.toml"), &inference)?;
            let registry = registry::Registry::load(&cfg)?;
            let default = &registry.default_entry().cfg;
            let runtime = Runtime::resolve(&cfg).await?;
            bench::run(default, &runtime, options).await
        }
        #[cfg(feature = "server")]
        Action::Speak(args) => speak(args).await,
    }
}

#[cfg(feature = "server")]
fn worker_lock() -> Result<(PathBuf, fs::File)> {
    let dir = xdg("XDG_CONFIG_HOME", ".config")?;
    private_dir(&dir)?;
    let new_lock = dir.join("worker.lock").symlink_metadata().is_err();
    let lock = fs::File::options()
        .create(true)
        .append(true)
        .open(dir.join("worker.lock"))?;
    lock.try_lock()
        .context("another Kirika command holds the worker lock (use kirika shutdown for an on-demand service)")?;
    if new_lock {
        setup::written(&dir.join("worker.lock"), setup::Kind::Lock, true);
    }
    Ok((dir, lock))
}

#[cfg(feature = "server")]
async fn speak(args: cli::Speak) -> Result<()> {
    let cli::Speak {
        inference,
        speech,
        output,
        seed,
    } = args;
    let (dir, _lock) = worker_lock()?;
    let cfg = Config::load(&dir.join("config.toml"), &inference)?;
    let mut speech = speech::Speech::from(speech);
    validate_text(&speech.text)?;
    let delivery = delivery::Delivery::load(&dir)?;
    delivery.apply(&mut speech)?;
    ensure!(
        output.is_some() || !delivery.quiet(),
        "scheduled quiet hours are active"
    );

    let runtime = Runtime::resolve(&cfg).await?;
    let voices = registry::Registry::load(&cfg)?;
    let request = voices
        .resolve(speech)
        .map_err(|err| anyhow::anyhow!(err.detail()))?;
    let speech = &request.speech;
    let mut wav = output.as_deref().map(export::Wav::new).transpose()?;
    let worker = Worker::registered(&voices, &runtime).await?;
    let mut seconds = 0.0;
    let mut first = None;
    let mut generation = 0.0;
    for (index, part) in delivery::segments(&speech.text).into_iter().enumerate() {
        let mut player = wav.is_none().then(|| playback::Player::new(None));
        let plan = voices.plan(&request, part, index == 0);
        let clip = worker
            .render(plan, seed, |chunk| {
                let adjusted = audio::adjust(chunk, speech.volume);
                if let Some(p) = &mut player {
                    p.push(&adjusted)?;
                }
                if let Some(w) = &mut wav {
                    w.push(&adjusted)?;
                }
                Ok(())
            })
            .await?;
        if let Some(player) = player {
            player.finish().await?;
        }
        seconds += clip.seconds();
        first.get_or_insert(clip.first_ms);
        generation += clip.generation_ms;
    }
    worker.stop().await?;
    if let Some(wav) = wav {
        wav.finish()?;
    }
    eprintln!(
        "{seconds:.2}s of speech, first PCM {:.0} ms, generation {generation:.0} ms",
        first.unwrap_or_default()
    );
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let cli = parse_cli(std::env::args_os()).unwrap_or_else(|e| e.exit());
    // Leave SIGINT and SIGTERM at their defaults for the stdio adapter.
    // Tokio shutdown would wait for an uncancellable terminal read to finish.
    if matches!(cli.command, Action::Mcp(_)) {
        return run(cli).await;
    }
    #[cfg(feature = "server")]
    if matches!(cli.command, Action::Serve(_)) {
        return run(cli).await;
    }
    let mut term = signal(SignalKind::terminate())?;
    tokio::select! {
        result = run(cli) => return result,
        _ = tokio::signal::ctrl_c() => {},
        _ = term.recv() => {},
    }
    bail!("interrupted")
}

#[cfg(all(test, feature = "server"))]
mod tests {
    use super::*;
    #[test]
    fn text_is_literal_in_both_languages() {
        for text in [
            "All twelve tests passed.",
            "テストが成功しました。",
            "API のビルド",
        ] {
            validate_text(text).unwrap();
        }
        for text in ["　", "hi\0there", "<|style:shouting|>hi"] {
            assert!(validate_text(text).is_err());
        }
    }
}
