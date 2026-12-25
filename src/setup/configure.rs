//! Apply an existing or freshly provisioned local speech configuration.
//! Hold the worker lock while applying settings. File writes take the manifest lock separately.
use super::{Options, Role, absent, manifest};
use crate::{
    Config, Family, Worker,
    backend::{Backend, Runtime},
    cache::Cache,
    cli::DefaultVoice,
    doctor, preparation,
    registry::Registry,
    token, voices, worker_lock, xdg,
};
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

pub(super) async fn manual(options: &Options) -> Result<()> {
    if let Some((_guard, installation)) = manifest::tracked_installation()? {
        ensure!(!installation.client, "use a separate home for local speech");
    }
    let (dir, _worker) = worker_lock()?;
    let cfg = existing(&dir.join("config.toml"), options)?;
    local(&dir, &cfg, options.role == Role::Headless).await
}

fn existing(path: &Path, options: &Options) -> Result<Config> {
    let local = &options.local;
    let manual = &options.manual;
    let mut cfg = Config::read(path, &local.inference, true)?;
    for (new, slot) in [
        (&local.engine, &mut cfg.engine),
        (&manual.cuda_engine, &mut cfg.cuda_engine),
        (&manual.vulkan_engine, &mut cfg.vulkan_engine),
    ] {
        if let Some(path) = new {
            // A worker for an unused backend need not be installed yet.
            *slot = Some(std::path::absolute(path)?);
        }
    }
    let mut changed = std::env::var_os("KIRIKA_MODEL").is_some();
    let supplied = local.model.is_some() || changed;
    if let Some(model) = &local.model {
        let model = model.canonicalize().context("resolve model path")?;
        changed |= cfg.model != model;
        cfg.model = model;
    }
    if let Some(family) = local.model_family.and_then(super::Choice::family) {
        ensure!(
            supplied || cfg.model_family == family,
            "changing model family requires --model FILE or managed setup"
        );
        cfg.model_family = family;
    } else if supplied {
        cfg.model_family = Family::detect(&cfg.model)?;
    }
    if changed || manual.speaker.is_some() || cfg.model_family != Family::Qwen {
        cfg.qwen_speaker = manual.speaker.clone();
        cfg.speaker_instructions = manual.speaker_instructions;
    }
    if supplied && cfg.model_family == Family::Qwen {
        cfg.discover_speakers()?;
    }
    ensure!(
        cfg.model_family == Family::Kokoro || local.languages.language_voice.is_empty(),
        "--language-voice requires --model-family kokoro"
    );
    cfg.configure_languages(&local.languages)?;
    if let Some(voice) = &local.voice {
        cfg.select_voice(voice)?;
    }
    if local.voice.is_some() || manual.speaker.is_some() {
        cfg.default_voice = None;
    }
    Ok(cfg)
}

pub(super) async fn local(dir: &Path, cfg: &Config, headless: bool) -> Result<()> {
    apply(dir, cfg, Check::Setup { headless }).await?;
    if let Some((_guard, mut m)) = manifest::tracked_installation()? {
        m.model = Some(cfg.model.clone());
        m.model_family = Some(cfg.model_family);
        m.save()?;
    }
    Ok(())
}

pub(crate) async fn default_voice(DefaultVoice { name, inference }: DefaultVoice) -> Result<()> {
    let (dir, _worker) = worker_lock()?;
    let mut cfg = Config::read(&dir.join("config.toml"), &inference, false)?;
    if cfg.models.is_empty() && cfg.qwen_speaker.is_none() {
        cfg.select_voice(&name)?;
        cfg.default_voice = None;
    } else {
        cfg.default_voice = Some(name);
    }
    apply(&dir, &cfg, Check::DefaultVoice).await
}

enum Check {
    Setup { headless: bool },
    DefaultVoice,
}

async fn apply(dir: &Path, cfg: &Config, check: Check) -> Result<()> {
    cfg.validate()?;
    let runtime = Runtime::resolve(cfg).await?;
    if runtime.backend == Backend::Cpu && cfg.model_family == Family::Higgs {
        eprintln!(
            "Higgs on CPU can take several minutes to prepare the voice and spoken error cache."
        );
    }
    if matches!(check, Check::Setup { .. }) {
        prepare_voice(cfg, &runtime).await?;
    }
    let registry = Registry::load(cfg)?;
    let default = &registry.default_entry().cfg;
    let worker = Worker::registered(&registry, &runtime).await?;
    worker.warmup().await?;
    worker.check_languages(default).await?;
    Cache::prepare(default, &worker).await?;
    worker.stop().await?;
    token::load_or_create(dir)?;
    if let Check::Setup { headless } = check {
        doctor::candidate(cfg, headless).await?;
    }
    write_config(dir, cfg)
}

pub(crate) fn write_config(dir: &Path, cfg: &Config) -> Result<()> {
    let config = dir.join("config.toml");
    let tmp = tempfile::NamedTempFile::new_in(dir)?;
    fs::write(tmp.path(), toml::to_string_pretty(&cfg)?)?;
    let new = config.symlink_metadata().is_err();
    tmp.persist(&config)?;
    manifest::written(&config, manifest::Kind::Personal, new);
    eprintln!("Saved {}", config.display());
    Ok(())
}

async fn prepare_voice(cfg: &Config, runtime: &Runtime) -> Result<()> {
    if cfg.model_family == Family::Kokoro
        || cfg.qwen_speaker.is_some()
        || cfg.default_voice.is_some()
    {
        return Ok(());
    }
    let dir = &cfg.voice_dir;
    if !absent(dir)? {
        voices::Reference::load(dir).context("incomplete voice, refusing to overwrite")?;
        return Ok(());
    }
    ensure!(
        cfg.model_family == Family::Higgs
            && dir == &xdg("XDG_DATA_HOME", ".local/share")?.join("voices/test"),
        "missing reference at {}. Use kirika voices create or kirika voices import, then select it with --voice NAME",
        dir.display()
    );
    preparation::bootstrap(cfg, runtime).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Action, Cli, audio,
        backend::{self, Mode},
        cli::Inference,
        parse_cli,
    };
    use clap::Parser;

    fn parse_manual(path: &Path, args: &[&str]) -> Result<Config> {
        let cli = Cli::try_parse_from(
            ["kirika", "setup", "local", "--configure-only"]
                .into_iter()
                .chain(args.iter().copied()),
        )?;
        let Action::Setup(opts) = cli.command else {
            unreachable!()
        };
        existing(path, &(*opts).into())
    }

    #[test]
    fn new_config_defaults_to_auto_and_accepts_one_worker() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cfg = parse_manual(
            &dir.path().join("config.toml"),
            &["--cuda-engine", "missing-cuda-worker"],
        )?;
        assert_eq!(cfg.backend, Mode::Auto);
        assert_eq!(cfg.device, None);
        assert!(cfg.cuda_engine.as_ref().unwrap().is_absolute());
        assert!(cfg.vulkan_engine.is_none());
        assert!(Cli::try_parse_from(["kirika", "bench", "--backend", "cpu"]).is_ok());
        assert!(cfg.voice_dir.ends_with("voices/test"));
        Ok(())
    }

    #[test]
    fn partial_updates_preserve_settings_and_overrides_are_temporary() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config.toml");
        let model = dir.path().join("model.gguf");
        fs::write(&model, crate::test_gguf::tagged("higgs_audio_tts"))?;
        fs::write(
            &path,
            format!(
                r#"
            model_family = "higgs"
            backend = "vulkan"
            device = "RTX 3060"
            engine = "/shared"
            model = {model:?}
            voice_dir = "/existing"
        "#
            ),
        )?;
        let cfg = parse_manual(&path, &["--cuda-engine", "Cargo.toml"])?;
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

    #[tokio::test]
    async fn preserves_reference_and_rejects_broken_pair() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cfg = Config {
            voice_dir: dir.path().into(),
            ..Config::fresh(dir.path())
        };
        let mut clip = audio::Clip::default();
        clip.push(&vec![1; 2 * audio::RATE as usize], 0.)?;
        clip.push(&i16::MAX.to_le_bytes(), 1.)?;
        clip.save(&dir.path().join("reference.wav"))?;
        let runtime = backend::tests::test_runtime().await;
        assert!(prepare_voice(&cfg, &runtime).await.is_err());
        fs::write(dir.path().join("reference.txt"), "Existing test line.\n")?;
        prepare_voice(&cfg, &runtime).await?;
        assert_eq!(
            voices::Reference::load(dir.path())?.reference_text,
            "Existing test line."
        );
        Ok(())
    }
}
