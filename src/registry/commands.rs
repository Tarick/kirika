use super::*;
use crate::cli::{Format, ModelCommand as Command, output};
use crate::{cli::Inference, setup, worker_lock, xdg};
use anyhow::bail;
use serde_json::json;
use std::{fs, path::Path};

fn local_registry() -> Result<Registry> {
    let dir = xdg("XDG_CONFIG_HOME", ".config")?;
    let cfg = Config::load(&dir.join("config.toml"), &Inference::default())?;
    Registry::load(&cfg)
}

pub fn list_voices(format: Format) -> Result<()> {
    crate::client::print_voices(local_registry()?.voice_catalog(), format)
}

fn read(dir: &Path) -> Result<Config> {
    let text = fs::read_to_string(dir.join("config.toml")).context("run kirika setup first")?;
    Ok(toml::from_str(&text)?)
}

fn add(dir: &Path, mut cfg: Config, reg: Registration) -> Result<()> {
    let id = reg.id.clone();
    ensure!(
        cfg.model != reg.path && !cfg.models.iter().any(|r| r.path == reg.path),
        "model file already registered"
    );
    cfg.models.push(reg);
    let catalog = Registry::load(&cfg)?;
    let entry = catalog.models.last().context("missing registration")?;
    setup::ensure_worker_family(&cfg, entry.cfg.model_family)?;
    setup::write_config(dir, &cfg)?;
    eprintln!("Registered {id} with {} voices", entry.list.voices.len());
    Ok(())
}

pub fn register_export(name: &str, model: &Path, alias: Option<String>) -> Result<()> {
    let dir = xdg("XDG_CONFIG_HOME", ".config")?;
    let cfg = read(&dir)?;
    let mut aliases = BTreeMap::new();
    let id = alias.unwrap_or_else(|| name.into());
    aliases.insert(name.to_owned(), id.clone());
    add(
        &dir,
        cfg,
        Registration {
            id,
            family: Family::Qwen,
            path: model.canonicalize()?,
            speaker: Some(name.into()),
            voice: None,
            trained: true,
            speaker_instructions: false,
            prefix: None,
            aliases,
        },
    )
}

#[derive(Serialize)]
struct ModelInfo<'a> {
    id: &'a str,
    family: Family,
    path: &'a Path,
    voices: Vec<&'a str>,
    default: bool,
}

impl ModelInfo<'_> {
    fn family_name(&self) -> &str {
        output::family_name(self.family.spec().id)
    }

    fn row(&self) -> [String; 4] {
        [
            self.id.escape_debug().to_string(),
            self.family_name().into(),
            self.voices.len().to_string(),
            if self.default { "✓" } else { "" }.into(),
        ]
    }
}

pub fn run(command: Command) -> Result<()> {
    match command {
        Command::List(output) | Command::Inspect { output, .. } => {
            let registry = local_registry()?;
            let format = output.format();
            let models: Vec<_> = registry
                .models
                .iter()
                .map(|entry| ModelInfo {
                    id: &entry.id,
                    family: entry.cfg.model_family,
                    path: &entry.cfg.model,
                    voices: registry
                        .details
                        .iter()
                        .filter(|(_, d)| d.model == entry.id)
                        .map(|(name, _)| name.as_str())
                        .collect(),
                    default: entry.id == registry.default_entry().id,
                })
                .collect();
            if let Command::Inspect { id, .. } = command {
                let model = models
                    .iter()
                    .find(|model| model.id == id)
                    .context("unknown model ID")?;
                if format == Format::Plain {
                    println!("Model    {}", model.id.escape_debug());
                    println!("Family   {}", model.family_name());
                    println!(
                        "Path     {}",
                        model.path.display().to_string().escape_debug()
                    );
                    println!("Default  {}", if model.default { "yes" } else { "no" });
                    println!("\n{}", output::count(model.voices.len(), "voice"));
                    println!(
                        "{}",
                        output::names(
                            model.voices.iter().copied(),
                            Some(&registry.list.default_voice)
                        )
                    );
                } else {
                    format.print(&json!(model));
                }
            } else if format == Format::Plain {
                let rows = models.iter().map(ModelInfo::row).collect();
                println!(
                    "{}",
                    output::table(["MODEL", "FAMILY", "VOICES", "DEFAULT"], rows)
                );
                println!(
                    "{} · {}",
                    output::count(models.len(), "model"),
                    output::count(registry.details.len(), "voice")
                );
            } else {
                format.print(&json!(models));
            }
            Ok(())
        }
        Command::Remove { id } => {
            let (dir, _lock) = worker_lock()?;
            let mut cfg = read(&dir)?;
            ensure!(
                id != cfg.model_family.spec().id,
                "the initial model is managed by setup"
            );
            let index = cfg
                .models
                .iter()
                .position(|r| r.id == id)
                .context("unknown model ID")?;
            cfg.models.remove(index);
            Registry::load(&cfg).context("cannot remove model, check other registrations and select another default voice first")?;
            setup::write_config(&dir, &cfg)
        }
        Command::Add {
            id,
            model,
            download,
            model_family,
            speaker,
            voice,
            speaker_instructions,
            trained,
            prefix,
            aliases,
        } => {
            let (dir, _lock) = worker_lock()?;
            let cfg = read(&dir)?;
            ensure!(
                id != cfg.model_family.spec().id && !cfg.models.iter().any(|r| r.id == id),
                "duplicate model ID {id}"
            );
            let mut names = BTreeMap::new();
            for alias in aliases {
                let (from, to) = alias.split_once('=').context("use --alias SPEAKER=NAME")?;
                valid(from)?;
                valid(to)?;
                ensure!(
                    names.insert(from.to_owned(), to.to_owned()).is_none(),
                    "duplicate alias for {from}"
                );
            }
            let path = match (model, download) {
                (Some(path), None) => path.canonicalize().context("resolve model path")?,
                (None, Some(package)) => setup::download_model(package)?,
                _ => bail!("choose either --model or --download"),
            };
            ensure!(path.is_file(), "expected a regular model file");
            let family = Family::detect(&path)?
                .or(model_family)
                .context("cannot detect family, supply --model-family")?;
            ensure!(
                model_family.is_none_or(|f| f == family),
                "incorrect --model-family"
            );
            add(
                &dir,
                cfg,
                Registration {
                    id,
                    family,
                    path,
                    speaker,
                    voice,
                    speaker_instructions,
                    trained,
                    prefix,
                    aliases: names,
                },
            )
        }
    }
}
