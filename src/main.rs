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
mod playback;
#[cfg(feature = "server")]
mod queue;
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
    cli::{Inference, Init},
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
    #[serde(default)]
    model_family: Family,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    qwen_speaker: Option<String>,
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

    fn read(path: &Path, inference: &Inference, create: bool) -> Result<Self> {
        let mut cfg = match fs::read_to_string(path) {
            Ok(s) => toml::from_str(&s).context("read Kirika config")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && create => Self {
                model_family: Family::Higgs,
                qwen_speaker: None,
                kokoro_voice: voices::kokoro_default(),
                languages: Vec::new(),
                kokoro_voices: Default::default(),
                engine: None,
                cuda_engine: None,
                vulkan_engine: None,
                model: PathBuf::new(),
                backend: Mode::Auto,
                device: None,
                voice_dir: xdg("XDG_DATA_HOME", ".local/share")?.join("voices/test"),
            },
            Err(e) => return Err(e).context("open Kirika config, run kirika init first"),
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

    fn initialize(path: &Path, init: &Init) -> Result<Self> {
        let mut cfg = Self::read(path, &init.inference, true)?;
        for (new, slot) in [
            (&init.engine, &mut cfg.engine),
            (&init.cuda_engine, &mut cfg.cuda_engine),
            (&init.vulkan_engine, &mut cfg.vulkan_engine),
        ] {
            if let Some(path) = new {
                // Only discovery should require an installed worker. The other
                // backend may be usable even if this path is currently missing.
                *slot = Some(std::path::absolute(path)?);
            }
        }
        if let Some(model) = &init.model {
            cfg.model = model.canonicalize().context("resolve model path")?;
        }
        let supplied = init.model.is_some() || std::env::var_os("KIRIKA_MODEL").is_some();
        if supplied && init.model_family.is_none() {
            if let Some(found) = Family::detect(&cfg.model)? {
                cfg.model_family = found;
            }
        } else if let Some(family) = init.model_family {
            ensure!(
                supplied || cfg.model_family == family,
                "changing family with init requires --model FILE, or run kirika setup --model-family {}",
                family.spec().id
            );
            cfg.model_family = family;
        }
        if supplied {
            cfg.qwen_speaker = init.speaker.clone();
        }
        ensure!(
            cfg.model_family == Family::Kokoro || init.languages.language_voice.is_empty(),
            "--language-voice requires --model-family kokoro"
        );
        cfg.configure_languages(&init.languages)?;
        if let Some(voice) = &init.voice {
            cfg.select_voice(voice, true)?;
        }
        cfg.validate()?;
        Ok(cfg)
    }

    fn select_voice(&mut self, voice: &str, create: bool) -> Result<()> {
        match self.model_family {
            Family::Qwen if self.qwen_speaker.is_some() => {
                ensure!(
                    self.qwen_speaker.as_deref() == Some(voice),
                    "this Qwen checkpoint has a fixed speaker, use init --model to change it"
                );
            }
            Family::Higgs if create => {
                self.voice_dir = xdg("XDG_DATA_HOME", ".local/share")?
                    .join("voices")
                    .join(voice);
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
            "missing model, use init --model <GGUF>"
        );
        if let Some(name) = &self.qwen_speaker {
            ensure!(
                self.model_family == Family::Qwen && speech::voice_name(name).is_ok(),
                "--speaker requires a Qwen3 CustomVoice model and a valid speaker name"
            );
        }
        self.model_family.check(&self.model)?;
        self.check_language_resources()?;
        ensure!(
            self.device.as_deref().is_none_or(|d| !d.trim().is_empty()),
            "empty --device selector"
        );
        Ok(())
    }

    async fn init_voice(&self, runtime: &Runtime, seed: u32) -> Result<()> {
        if self.model_family == Family::Kokoro || self.qwen_speaker.is_some() {
            return Ok(());
        }
        let dir = &self.voice_dir;
        if dir.exists() {
            voices::Reference::load(dir).context("incomplete voice, refusing to overwrite")?;
            eprintln!("Reusing {}", dir.display());
            return Ok(());
        }
        ensure!(
            self.model_family == Family::Higgs,
            "Qwen3 Base needs a reference. Run kirika voices import NAME --source PATH, then init --voice NAME"
        );
        let parent = dir.parent().context("missing voice parent")?;
        private_dir(parent)?;
        let staging = tempfile::tempdir_in(parent)?;
        let worker = Worker::start(self, runtime, None).await?;
        let clip = worker
            .synthesize(SCRIPT, None, None, seed, |_| Ok(()))
            .await?;
        worker.stop().await?;
        clip.save(&staging.path().join("reference.wav"))?;
        audio::validate_reference(&staging.path().join("reference.wav"))?;
        fs::write(staging.path().join("reference.txt"), format!("{SCRIPT}\n"))?;
        fs::rename(staging.path(), dir)?;
        setup::written(dir, setup::Kind::Voice, true);
        eprintln!(
            "Created {:.2}s test voice in {}",
            clip.seconds(),
            dir.display()
        );
        Ok(())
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
        Action::Paths(cli::Paths { json }) => setup::show(json),
        Action::Uninstall(opts) => setup::remove(opts),
        Action::Repair => setup::repair().await,
        Action::Update => setup::update(),
        Action::Config(cli::Config { settings, reset }) => client::configure(&settings, reset),
        Action::Doctor(opts) => doctor::run(opts).await,
        #[cfg(feature = "server")]
        Action::InspectVoice(opts) | Action::Voices(VoiceCommand::Inspect(opts)) => {
            doctor::inspect(opts).await
        }
        #[cfg(feature = "server")]
        Action::Voices(VoiceCommand::Preview(opts)) => doctor::inspect(opts.into()).await,
        Action::Mcp(cli::Mcp { route, options }) => mcp::run(route.client()?, options).await,
        #[cfg(feature = "server")]
        Action::Shutdown => demand::shutdown().await,
        Action::Queue(http) => http.control_client()?.print(RequestKind::Queue).await,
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
        Action::Voices(VoiceCommand::List(cli::List { json, http })) => {
            http.control_client()?.list_voices(json).await
        }
        Action::Status(cli::Status { id, http }) => {
            http.control_client()?.print(RequestKind::Status(id)).await
        }
        Action::Notify(args) => args.run().await,
        #[cfg(feature = "server")]
        Action::ImportVoice(cli::ImportVoice { name, options })
        | Action::Voices(VoiceCommand::Import(cli::Import { name, options })) => {
            let (_dir, _lock) = worker_lock()?;
            import::run(name, options).await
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
        Action::Serve(opts) => {
            let (dir, _lock) = worker_lock()?;
            service::serve(&dir, opts).await
        }
        #[cfg(feature = "server")]
        Action::Init(init) => {
            let (dir, _lock) = worker_lock()?;
            let cfg = Config::initialize(&dir.join("config.toml"), &init)?;
            save_config(&dir, cfg, Some(init.seed), init.check_installation).await
        }
        #[cfg(feature = "server")]
        Action::Voices(VoiceCommand::Default(cli::DefaultVoice { name, inference })) => {
            let (dir, _lock) = worker_lock()?;
            let mut cfg = Config::read(&dir.join("config.toml"), &inference, false)?;
            cfg.select_voice(&name, false)?;
            cfg.validate()?;
            save_config(&dir, cfg, None, None).await
        }
        #[cfg(feature = "server")]
        Action::Bench(cli::Bench { inference, options }) => {
            let (dir, _lock) = worker_lock()?;
            let cfg = Config::load(&dir.join("config.toml"), &inference)?;
            let runtime = Runtime::resolve(&cfg).await?;
            bench::run(&cfg, &runtime, options).await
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
async fn save_config(
    dir: &Path,
    cfg: Config,
    seed: Option<u32>,
    check: Option<String>,
) -> Result<()> {
    let config = dir.join("config.toml");
    let runtime = Runtime::resolve(&cfg).await?;
    if runtime.backend == backend::Backend::Cpu && cfg.model_family == Family::Higgs {
        eprintln!(
            "Higgs on CPU can be slow. Initializing the voice and spoken error cache may take several minutes."
        );
    }
    if let Some(seed) = seed {
        cfg.init_voice(&runtime, seed).await?;
    }
    let voices = voices::Library::configured(&cfg, false)?;
    let worker = Worker::start(&cfg, &runtime, Some(&voices)).await?;
    worker.warmup().await?;
    worker.check_languages(&cfg).await?;
    cache::Cache::prepare(&cfg, &worker).await?;
    worker.stop().await?;
    token::load_or_create(dir)?;
    if let Some(mode) = check {
        doctor::candidate(&cfg, mode == "headless").await?;
    }
    let tmp = tempfile::NamedTempFile::new_in(dir)?;
    fs::write(tmp.path(), toml::to_string_pretty(&cfg)?)?;
    let new = config.symlink_metadata().is_err();
    tmp.persist(&config)?;
    setup::written(&config, setup::Kind::Personal, new);
    eprintln!("Saved {}", config.display());
    Ok(())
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
    let voices = voices::Library::configured(&cfg, true)?;
    voices
        .list()
        .resolve(&mut speech)
        .map_err(|err| anyhow::anyhow!(err.detail()))?;
    let mut wav = output.as_deref().map(export::Wav::new).transpose()?;
    let worker = Worker::start(&cfg, &runtime, Some(&voices)).await?;
    let mut seconds = 0.0;
    let mut first = None;
    let mut generation = 0.0;
    for (index, part) in delivery::segments(&speech.text).into_iter().enumerate() {
        let mut player = wav.is_none().then(|| playback::Player::new(None));
        let prompt = speech.prompt(part, index == 0);
        let clip = worker
            .synthesize(
                &prompt,
                voices.preset(&speech),
                speech.language.as_deref(),
                seed,
                |chunk| {
                    let adjusted = audio::adjust(chunk, speech.volume);
                    if let Some(p) = &mut player {
                        p.push(&adjusted)?;
                    }
                    if let Some(w) = &mut wav {
                        w.push(&adjusted)?;
                    }
                    Ok(())
                },
            )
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
    use clap::Parser;

    fn initialize(path: &Path, cli: Cli) -> Result<Config> {
        let Action::Init(init) = cli.command else {
            unreachable!()
        };
        Config::initialize(path, &init)
    }

    #[test]
    fn new_config_defaults_to_auto_and_accepts_one_worker() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cli = Cli::try_parse_from([
            "kirika",
            "init",
            "--cuda-engine",
            "missing-cuda-worker",
            "--model",
            "Cargo.toml",
        ])?;
        let cfg = initialize(&dir.path().join("config.toml"), cli)?;
        assert_eq!(cfg.backend, Mode::Auto);
        assert_eq!(cfg.device, None);
        assert!(cfg.cuda_engine.as_ref().unwrap().is_absolute());
        assert!(cfg.vulkan_engine.is_none());
        assert!(Cli::try_parse_from(["kirika", "bench", "--backend", "cpu"]).is_ok());
        assert!(Cli::try_parse_from(["kirika", "init", "--voice", "../unsafe"]).is_err());
        let named = Cli::try_parse_from([
            "kirika",
            "init",
            "--model",
            "Cargo.toml",
            "--voice",
            "assistant-2",
        ])?;
        let cfg = initialize(&dir.path().join("config.toml"), named)?;
        assert!(cfg.voice_dir.ends_with("kirika/voices/assistant-2"));
        Ok(())
    }

    #[test]
    fn partial_updates_preserve_legacy_settings_and_overrides_are_temporary() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            r#"
            backend = "vulkan"
            device = "RTX 3060"
            engine = "/shared"
            model = "Cargo.toml"
            voice_dir = "/existing"
        "#,
        )?;
        let cli = Cli::try_parse_from(["kirika", "init", "--cuda-engine", "Cargo.toml"])?;
        let cfg = initialize(&path, cli)?;
        assert_eq!(cfg.backend, Mode::Vulkan);
        assert_eq!(cfg.engine.as_deref(), Some(Path::new("/shared")));
        assert_eq!(cfg.voice_dir, Path::new("/existing"));
        fs::write(&path, toml::to_string(&cfg)?)?;
        for cmd in [
            vec!["kirika", "bench", "--backend", "cuda", "--device", "auto"],
            vec![
                "kirika",
                "--device",
                "auto",
                "speak",
                "--backend",
                "cuda",
                "hi",
            ],
        ] {
            let inference = match parse_cli(cmd)?.command {
                Action::Bench(opts) => opts.inference,
                Action::Speak(opts) => opts.inference,
                _ => unreachable!(),
            };
            let tmp = Config::load(&path, &inference)?;
            assert_eq!(tmp.backend, Mode::Cuda);
            assert_eq!(tmp.device, None);
        }
        let saved = Config::load(&path, &Inference::default())?;
        assert_eq!(saved.backend, Mode::Vulkan);
        assert_eq!(saved.device.as_deref(), Some("RTX 3060"));
        assert_eq!(saved.cuda_engine, cfg.cuda_engine);
        Ok(())
    }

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

    #[tokio::test]
    async fn preserves_reference_and_rejects_broken_pair() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cfg = Config {
            model_family: Family::Higgs,
            qwen_speaker: None,
            kokoro_voice: voices::kokoro_default(),
            languages: Vec::new(),
            kokoro_voices: Default::default(),
            engine: None,
            cuda_engine: None,
            vulkan_engine: None,
            model: "unused".into(),
            backend: Mode::Vulkan,
            device: None,
            voice_dir: dir.path().into(),
        };
        let mut clip = audio::Clip::default();
        clip.push(&vec![1; 2 * audio::RATE as usize], 0.)?;
        clip.push(&i16::MAX.to_le_bytes(), 1.)?;
        clip.save(&dir.path().join("reference.wav"))?;
        let runtime = backend::tests::test_runtime().await;
        assert!(cfg.init_voice(&runtime, 42).await.is_err());
        fs::write(dir.path().join("reference.txt"), "Existing test line.\n")?;
        cfg.init_voice(&runtime, 42).await?;
        assert_eq!(
            voices::Reference::load(dir.path())?.reference_text,
            "Existing test line."
        );
        Ok(())
    }
}
