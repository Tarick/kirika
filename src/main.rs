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

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use client::{Client, RequestKind};
use paths::xdg;
use protocol::Playback;
use speech::Speech;
use std::{
    fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};
use tokio::signal::unix::{SignalKind, signal};

#[cfg(feature = "server")]
use {
    backend::{Mode, Runtime},
    clap::Args,
    engine::Worker,
    model::Family,
    protocol::DEFAULT_PORT,
    serde::{Deserialize, Serialize},
};

#[cfg(feature = "server")]
const SCRIPT: &str = "Good morning. The build has finished and all the tests have passed. You can review the changes whenever you are ready.";

#[derive(Parser)]
#[command(version)]
#[cfg_attr(feature = "server", command(about))]
#[cfg_attr(
    not(feature = "server"),
    command(about = "Kirika notification client and MCP adapter")
)]
struct Cli {
    /// Use a private application directory instead of XDG (also KIRIKA_HOME).
    #[arg(long, global = true)]
    home: Option<PathBuf>,
    #[cfg(feature = "server")]
    /// Override the saved mode. Setup and init persist changes. Defaults to auto on first setup.
    #[arg(long, global = true, value_enum)]
    backend: Option<Mode>,
    #[cfg(feature = "server")]
    /// Device name, description substring or PCI address. Use auto to clear a saved selector.
    #[arg(long, global = true)]
    device: Option<String>,
    #[arg(long, global = true, help = format!("Override the HTTP port (Kirika default {})", protocol::DEFAULT_PORT))]
    port: Option<u16>,
    /// HTTP destination. Overrides KIRIKA_SERVER and the saved client address.
    #[arg(long, global = true, value_name = "HOST[:PORT] or URL")]
    server: Option<String>,
    /// Private token file. Overrides KIRIKA_TOKEN_FILE and the saved client path.
    #[arg(long, global = true, value_name = "PATH")]
    token_file: Option<PathBuf>,
    /// Where to play HTTP speech. Defaults to server.
    #[arg(long, global = true, value_enum)]
    playback: Option<Playback>,
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum VoiceCommand {
    /// List running server voices by language, or emit compact JSON when redirected.
    List {
        /// Print indented JSON.
        #[arg(long)]
        json: bool,
    },
    #[cfg(feature = "server")]
    /// Import one speaker from recordings. Stop serve first.
    Import {
        #[arg(value_parser = speech::voice_name)]
        name: String,
        #[command(flatten)]
        options: import::Options,
    },
    #[cfg(feature = "server")]
    /// Inspect a local voice and its references.
    Inspect(doctor::Inspect),
    #[cfg(feature = "server")]
    /// Play a reference through PipeWire without synthesizing speech.
    Preview(doctor::Preview),
    #[cfg(feature = "server")]
    /// Select an existing default voice. Stop serve first.
    Default {
        #[arg(value_parser = speech::voice_name)]
        name: String,
    },
    #[cfg(feature = "server")]
    /// Fit a speaker embedding or fine-tune Qwen3-TTS from a retained dataset.
    Train(training::Train),
    #[cfg(feature = "server")]
    /// Convert a trained voice to an audio.cpp GGUF.
    Export(training::Export),
}

#[derive(Subcommand)]
enum Action {
    /// Install this binary, configure storage and prepare optional components.
    Setup(setup::Options),
    /// Write a completion script for this build.
    #[command(hide = true)]
    Completions { shell: clap_complete::Shell },
    /// Print the resolved installation and storage locations.
    Paths {
        #[arg(long)]
        json: bool,
    },
    /// Preview or remove files owned by this installation.
    Uninstall(setup::Removal),
    /// Check managed files and restore missing components.
    Repair,
    /// Install a new release from GitHub.
    Update,
    #[cfg(feature = "server")]
    /// Configure local speech and initialize the default voice.
    Init(Init),
    #[cfg(feature = "server")]
    /// Build a local voice from one speaker's recordings. Stop serve first.
    ImportVoice {
        #[arg(long, value_parser = speech::voice_name)]
        name: String,
        #[command(flatten)]
        options: import::Options,
    },
    #[cfg(feature = "server")]
    /// Serve local speech over HTTP. Use --simulate for silent tests.
    Serve(service::Options),
    /// Show or update the server address, private token path and playback destination.
    Config {
        /// Remove the saved client settings and keep the token file.
        #[arg(long)]
        reset: bool,
    },
    /// Expose speech, voice discovery and queue controls over MCP stdio.
    Mcp(mcp::Options),
    #[cfg(feature = "server")]
    /// Shut down the local HTTP service started on demand by MCP.
    Shutdown,
    /// List server voices or manage local voice recordings and training.
    #[command(subcommand)]
    Voices(VoiceCommand),
    /// Check local setup, credentials and server connectivity.
    Doctor(doctor::Options),
    #[cfg(feature = "server")]
    /// Inspect local voice references and optionally preview a recording.
    InspectVoice(doctor::Inspect),
    /// List active and pending notifications without exposing message text.
    Queue,
    /// Cancel a queued or active notification.
    Cancel { id: String },
    /// Stop the current notification and clear pending speech.
    Stop,
    /// Silence notifications until unmuted or the specified time elapses.
    Mute {
        #[arg(long = "for", value_parser = protocol::duration_seconds, value_name = "DURATION")]
        seconds: Option<u64>,
    },
    /// End manual mute. Scheduled quiet hours still apply.
    Unmute,
    /// Load the idle model now and wait for it to become available.
    Warmup,
    /// Check HTTP readiness or look up an individual notification.
    Status { id: Option<String> },
    #[cfg_attr(
        feature = "server",
        command(about = "Speak locally, or queue a notification on the HTTP service with --http.")
    )]
    #[cfg_attr(
        not(feature = "server"),
        command(about = "Queue a notification on the Kirika server over HTTP.")
    )]
    Speak {
        #[command(flatten)]
        speech: Speech,
        /// Submit to the running service (automatic in client-only builds).
        #[arg(long)]
        #[cfg_attr(feature = "server", arg(conflicts_with = "seed"))]
        http: bool,
        /// Optional Idempotency-Key for safe HTTP retries.
        #[arg(long)]
        #[cfg_attr(feature = "server", arg(requires = "http"))]
        event_id: Option<String>,
        /// Wait for the terminal job state and exit unsuccessfully on failure.
        #[arg(long)]
        #[cfg_attr(feature = "server", arg(requires = "http"))]
        wait: bool,
        /// Silently save a new WAV file. With HTTP, download from the server.
        #[arg(long, conflicts_with = "playback")]
        output: Option<PathBuf>,
        #[cfg(feature = "server")]
        #[arg(long, default_value_t = 42)]
        seed: u32,
    },
    #[cfg(feature = "server")]
    /// Measure cold and warm synthesis with the configured voice.
    Bench(bench::Options),
}

#[cfg(feature = "server")]
#[derive(Args)]
struct Init {
    #[command(flatten)]
    languages: language::LanguageOptions,
    // Setup checks the candidate before atomically replacing a working configuration.
    #[arg(long, hide=true, value_parser=["desktop","headless"])]
    check_installation: Option<String>,
    /// Shared worker path for backends without a dedicated executable.
    #[arg(long)]
    engine: Option<PathBuf>,
    /// Path to a CUDA-enabled audiocpp_server.
    #[arg(long)]
    cuda_engine: Option<PathBuf>,
    /// Path to a Vulkan-enabled audiocpp_server.
    #[arg(long)]
    vulkan_engine: Option<PathBuf>,
    /// Family of the supplied GGUF. Detected automatically for recent audio.cpp files.
    #[arg(long, value_enum)]
    model_family: Option<Family>,
    /// Path to the local audio.cpp TTS GGUF.
    #[arg(long)]
    model: Option<PathBuf>,
    /// Packaged speaker in a Qwen3 CustomVoice GGUF. Omit for Base cloning.
    #[arg(long, requires="model", conflicts_with="voice", value_parser = speech::voice_name)]
    speaker: Option<String>,
    /// Select a Kokoro preset or a reference voice. Only Higgs creates new voices.
    #[arg(long, value_parser = speech::voice_name)]
    voice: Option<String>,
    #[arg(long, default_value_t = 42)]
    seed: u32,
}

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
    fn load(path: &Path, cli: &Cli) -> Result<Self> {
        let cfg = Self::load_unvalidated(path, cli)?;
        cfg.validate()?;
        Ok(cfg)
    }

    fn load_unvalidated(path: &Path, cli: &Cli) -> Result<Self> {
        let mut cfg = match fs::read_to_string(path) {
            Ok(s) => toml::from_str(&s).context("read Kirika config")?,
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    && matches!(cli.command, Action::Init(_)) =>
            {
                Self {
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
                }
            }
            Err(e) => return Err(e).context("open Kirika config, run kirika init first"),
        };
        if let Some(path) = std::env::var_os("KIRIKA_MODEL") {
            cfg.model = std::path::absolute(path)?;
        } else if let Some(dir) = std::env::var_os("KIRIKA_MODELS_DIR")
            && let Some(file) = cfg.model.file_name()
        {
            cfg.model = paths::absolute(Path::new(&dir))?.join(file);
        }
        cfg.apply_backend(cli.backend, cli.device.as_deref())?;
        if let Action::Init(init) = &cli.command {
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
            cfg.configure_languages(&init.languages)?;
            if let Some(voice) = &init.voice {
                cfg.select_voice(voice, true)?;
            }
        } else if let Action::Voices(VoiceCommand::Default { name }) = &cli.command {
            cfg.select_voice(name, false)?;
        }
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
    // Local commands ignore the remote environment. Clients never take the worker lock.
    #[cfg(feature = "server")]
    if matches!(
        cli.command,
        Action::Config { .. }
            | Action::Queue
            | Action::Cancel { .. }
            | Action::Stop
            | Action::Mute { .. }
            | Action::Unmute
            | Action::Warmup
            | Action::Mcp(_)
            | Action::Voices(VoiceCommand::List { .. })
            | Action::Status { .. }
            | Action::Speak { http: true, .. }
    ) {
        ensure!(
            cli.backend.is_none() && cli.device.is_none(),
            "set inference options on the real server"
        );
    }
    let client = || {
        Client::new(
            cli.server.as_deref(),
            cli.port,
            cli.token_file.as_deref(),
            cli.playback,
        )
    };
    match cli.command {
        Action::Setup(_) => setup::run(cli).await,
        Action::Completions { shell } => {
            setup::completions::print(shell);
            Ok(())
        }
        Action::Paths { json } => setup::show(json),
        Action::Uninstall(opts) => setup::remove(opts),
        Action::Repair => setup::repair().await,
        Action::Update => setup::update(),
        Action::Config { reset } => {
            ensure!(
                cli.port.is_none(),
                "include the port in --server HOST:PORT when saving client settings"
            );
            client::configure(cli.server, cli.token_file, cli.playback, reset)
        }
        Action::Doctor(ref opts) => doctor::run(opts, &cli).await,
        #[cfg(feature = "server")]
        Action::InspectVoice(opts) | Action::Voices(VoiceCommand::Inspect(opts)) => {
            doctor::inspect(opts).await
        }
        #[cfg(feature = "server")]
        Action::Voices(VoiceCommand::Preview(opts)) => doctor::inspect(opts.into()).await,
        Action::Mcp(opts) => mcp::run(client()?, opts).await,
        #[cfg(feature = "server")]
        Action::Shutdown => {
            ensure!(
                cli.server.is_none()
                    && cli.port.is_none()
                    && cli.token_file.is_none()
                    && cli.playback.is_none(),
                "shutdown only applies to the local profile"
            );
            demand::shutdown().await
        }
        Action::Queue => client()?.print(RequestKind::Queue).await,
        Action::Cancel { id } => client()?.print(RequestKind::Cancel(id)).await,
        Action::Stop => client()?.print(RequestKind::Stop).await,
        Action::Mute { seconds } => client()?.print(RequestKind::Mute(seconds)).await,
        Action::Unmute => client()?.print(RequestKind::Unmute).await,
        Action::Warmup => client()?.print(RequestKind::Warmup).await,
        Action::Voices(VoiceCommand::List { json }) => client()?.list_voices(json).await,
        Action::Status { id } => client()?.print(RequestKind::Status(id)).await,
        Action::Speak {
            #[cfg(feature = "server")]
                http: true,
            speech,
            event_id,
            wait,
            output,
            ..
        } => {
            client()?
                .print(RequestKind::Notify {
                    speech,
                    event_id,
                    wait,
                    output,
                })
                .await
        }
        #[cfg(feature = "server")]
        _ => run_local(cli).await,
    }
}

#[cfg(feature = "server")]
async fn run_local(mut cli: Cli) -> Result<()> {
    ensure!(
        cli.server.is_none() && cli.token_file.is_none() && cli.playback.is_none(),
        "--server, --token-file and --playback require a client command such as speak --http"
    );
    if !matches!(cli.command, Action::Serve(_)) {
        ensure!(
            cli.port.is_none(),
            "--port requires serve or a client command such as speak --http"
        );
    }
    if matches!(&cli.command, Action::Serve(opts) if opts.simulate) {
        ensure!(
            cli.backend.is_none() && cli.device.is_none(),
            "set inference options on the real server"
        );
    }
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
    match cli.command {
        Action::ImportVoice { name, options }
        | Action::Voices(VoiceCommand::Import { name, options }) => {
            ensure!(
                cli.backend.is_none() && cli.device.is_none(),
                "import-voice runs on the CPU, omit --backend and --device"
            );
            return import::run(name, options).await;
        }
        Action::Voices(VoiceCommand::Train(opts)) => {
            ensure!(
                cli.backend.is_none() && cli.device.is_none(),
                "omit inference options for training, use --train-device with --method full"
            );
            return training::train(opts).await;
        }
        Action::Voices(VoiceCommand::Export(opts)) => {
            ensure!(
                cli.backend.is_none() && cli.device.is_none(),
                "omit inference options for export"
            );
            return training::export(opts).await;
        }
        _ => {}
    }
    let config = dir.join("config.toml");
    if let Action::Serve(ref opts) = cli.command {
        let cfg = (!opts.simulate)
            .then(|| Config::load(&config, &cli))
            .transpose()?;
        return service::serve(&dir, cli.port.unwrap_or(DEFAULT_PORT), opts, cfg).await;
    }
    let cfg = Config::load(&config, &cli)?;
    if let Action::Speak { speech, output, .. } = &mut cli.command {
        ensure!(
            speech.expires_in.is_none() && speech.group.is_none() && speech.priority.is_none(),
            "queue options require speak --http"
        );
        validate_text(&speech.text)?;
        let delivery = delivery::Delivery::load(&dir)?;
        delivery.apply(speech)?;
        ensure!(
            output.is_some() || !delivery.quiet(),
            "scheduled quiet hours are active"
        );
    }
    let runtime = Runtime::resolve(&cfg).await?;
    match cli.command {
        action @ (Action::Init(_) | Action::Voices(VoiceCommand::Default { .. })) => {
            if runtime.backend == backend::Backend::Cpu && cfg.model_family == Family::Higgs {
                eprintln!(
                    "Higgs on CPU can be slow. Initializing the voice and spoken error cache may take several minutes."
                );
            }
            let check = if let Action::Init(init) = action {
                cfg.init_voice(&runtime, init.seed).await?;
                init.check_installation
            } else {
                None
            };
            let voices = voices::Library::configured(&cfg, false)?;
            let worker = Worker::start(&cfg, &runtime, Some(&voices)).await?;
            worker.warmup().await?;
            worker.check_languages(&cfg).await?;
            cache::Cache::prepare(&cfg, &worker).await?;
            worker.stop().await?;
            token::load_or_create(&dir)?;
            if let Some(mode) = check {
                doctor::candidate(&cfg, mode == "headless").await?;
            }
            let tmp = tempfile::NamedTempFile::new_in(&dir)?;
            fs::write(tmp.path(), toml::to_string_pretty(&cfg)?)?;
            let new = config.symlink_metadata().is_err();
            tmp.persist(&config)?;
            setup::written(&config, setup::Kind::Personal, new);
            eprintln!("Saved {}", config.display());
            Ok(())
        }
        Action::Bench(opts) => bench::run(&cfg, &runtime, opts).await,
        Action::Speak {
            mut speech,
            output,
            seed,
            ..
        } => {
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
        _ => {
            unreachable!("handled before worker startup")
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let mut cli = Cli::parse();
    setup::wizard(&mut cli)?;
    paths::select(cli.home.clone())?;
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

#[test]
fn voice_listing_has_one_cli_spelling() {
    assert!(Cli::try_parse_from(["kirika", "voices", "list", "--json"]).is_ok());
    assert!(Cli::try_parse_from(["kirika", "list-voices"]).is_err());
    assert!(Cli::try_parse_from(["kirika", "voice", "list"]).is_err());
}

#[cfg(all(test, not(feature = "server")))]
#[test]
fn client_only_commands() -> Result<()> {
    for args in [
        &["status", "job-1"][..],
        &["mcp", "--server", "desktop:8765"],
        &["speak", "--event-id", "event-1", "Finished."],
        &["speak", "--http", "完了しました。"],
        &["speak", "--output", "test.wav", "test"],
        &["speak", "--wait", "--expires-in", "60s", "test"],
        &["queue"],
        &["cancel", "job-1"],
        &["doctor"],
    ] {
        Cli::try_parse_from(["kirika"].iter().chain(args))?;
    }
    for args in [
        &["init"][..],
        &["voices", "train", "demo"],
        &["import-voice", "--name", "test", "--source", "."],
        &["serve"],
        &["bench"],
        &["speak", "--backend", "cuda", "test"],
        &["speak", "--device", "auto", "test"],
        &["speak", "--seed", "1", "test"],
    ] {
        assert!(
            Cli::try_parse_from(["kirika"].iter().chain(args)).is_err(),
            "{args:?}"
        );
    }
    Ok(())
}

#[cfg(all(test, feature = "server"))]
mod tests {
    use super::*;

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
        let cfg = Config::load(&dir.path().join("config.toml"), &cli)?;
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
        let cfg = Config::load(&dir.path().join("config.toml"), &named)?;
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
        let cfg = Config::load(&path, &cli)?;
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
            let tmp = Config::load(&path, &Cli::try_parse_from(cmd)?)?;
            assert_eq!(tmp.backend, Mode::Cuda);
            assert_eq!(tmp.device, None);
        }
        let saved = Config::load(&path, &Cli::try_parse_from(["kirika", "bench"])?)?;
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
