//! Preview a concrete model before any downloads. Only backend discovery repeats
//! at runtime. Never implicitly change a saved voice family.
use super::{Manifest, Options, desktop, prompt, variable};
use crate::{
    Config, Family,
    backend::{Mode, Runtime},
    language, model,
};
use anyhow::{Context, Result, ensure};
use clap::ValueEnum;
use std::{fs, path::PathBuf, process::Command};

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub enum Choice {
    Auto,
    Higgs,
    Kokoro,
    #[value(name = "qwen3-tts", alias = "qwen3-tts-0.6b")]
    Qwen,
}

impl Choice {
    fn family(self) -> Option<Family> {
        match self {
            Self::Auto => None,
            Self::Higgs => Some(Family::Higgs),
            Self::Kokoro => Some(Family::Kokoro),
            Self::Qwen => Some(Family::Qwen),
        }
    }
}

pub struct Plan {
    pub interactive: bool,
    pub cfg: Config,
    pub spec: &'static model::Model,
    pub selected: Option<PathBuf>,
    pub recommended: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct Budget {
    pub total: u64,
    pub free: u64,
}

pub fn recommend(mode: Mode, memory: Option<Budget>) -> Family {
    if mode != Mode::Cpu
        && memory.is_some_and(|m| m.total >= 8192 && m.free >= 6144 && m.free <= m.total)
    {
        Family::Higgs
    } else {
        Family::Kokoro
    }
}

fn matches_card(selector: Option<&str>, pci: &str, name: &str) -> bool {
    selector.is_none_or(|s| {
        pci.trim_start_matches('0')
            .eq_ignore_ascii_case(s.trim_start_matches('0'))
            || name.to_lowercase().contains(&s.to_lowercase())
    })
}

// Driver memory counters distinguish dedicated VRAM from the system-memory
// heaps reported by Vulkan on integrated graphics. All sizes here are MiB.
fn hardware(selector: Option<&str>) -> Option<Budget> {
    let mut cards = Vec::new();
    if let Ok(output) = Command::new("nvidia-smi")
        .args([
            "--query-gpu=pci.bus_id,name,memory.total,memory.free",
            "--format=csv,noheader,nounits",
        ])
        .output()
        && output.status.success()
    {
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let cols: Vec<_> = line.split(',').map(str::trim).collect();
            if let [pci, name, total, free] = cols.as_slice()
                && matches_card(selector, pci, name)
            {
                cards.push(Budget {
                    total: total.parse().ok()?,
                    free: free.parse().ok()?,
                });
            }
        }
    }
    if cards.is_empty()
        && let Ok(entries) = fs::read_dir("/sys/class/drm")
    {
        for entry in entries.flatten() {
            let filename = entry.file_name();
            // Ignore connectors and render nodes referring to the same PCI card.
            if !filename
                .to_str()
                .and_then(|name| name.strip_prefix("card"))
                .is_some_and(|n| n.parse::<u32>().is_ok())
            {
                continue;
            }
            let device = entry.path().join("device");
            let Ok(path) = device.canonicalize() else {
                continue;
            };
            let Some(id) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !id.contains(':') || !matches_card(selector, id, "AMD Radeon") {
                continue;
            }
            let read = |field: &str| {
                fs::read_to_string(path.join(field))
                    .ok()?
                    .trim()
                    .parse::<u64>()
                    .ok()
            };
            if let (Some(total), Some(used)) =
                (read("mem_info_vram_total"), read("mem_info_vram_used"))
            {
                cards.push(Budget {
                    total: total >> 20,
                    free: total.saturating_sub(used) >> 20,
                })
            }
        }
    }
    if cards.len() == 1 { cards.pop() } else { None }
}

pub fn verified_budget(runtime: &Runtime) -> Option<Budget> {
    let card = &runtime.device;
    // An integrated GPU's shared heap is not a dedicated VRAM budget.
    if card.integrated() {
        return None;
    }
    let driver = card.pci_bus_id.as_deref().and_then(|id| hardware(Some(id)));
    let inventory = card.memory.as_ref().and_then(|m| {
        Some(Budget {
            total: m.total_bytes? >> 20,
            free: m.free_bytes? >> 20,
        })
    });
    match (driver, inventory) {
        (Some(d), Some(i)) => Some(Budget {
            total: d.total.min(i.total),
            free: d.free.min(i.free),
        }),
        (None, m) if card.nvidia() => m,
        _ => driver,
    }
}

fn host_memory() -> Option<u64> {
    fs::read_to_string("/proc/meminfo")
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("MemAvailable:"))?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()
        .map(|k| k / 1024)
}

fn preview(
    family: Family,
    spec: &model::Model,
    recommended: bool,
    requested: Mode,
    effective: &Result<Mode>,
    budget: Option<Budget>,
    ram: Option<u64>,
) {
    if let Some(v) = budget {
        eprintln!("GPU memory  {} MiB free of {} MiB", v.free, v.total);
    }
    if let Some(mib) = ram {
        eprintln!("System RAM  {mib} MiB available");
    }
    let reason = if !recommended {
        "Selected"
    } else if family == Family::Higgs {
        "Recommended for available GPU memory"
    } else if requested == Mode::Cpu {
        "Recommended for CPU"
    } else {
        "Recommended for limited or unknown dedicated GPU memory"
    };
    eprintln!(
        "{reason} • {} ({} MB)",
        spec.description,
        spec.size.div_ceil(1_000_000)
    );
    match effective {
        Ok(Mode::Cpu) => eprintln!("Hardware    CPU"),
        Ok(Mode::Auto | Mode::Gpu) => {
            eprintln!("Hardware    GPU (prefer CUDA on NVIDIA, then Vulkan)")
        }
        Ok(mode) => eprintln!("Hardware    GPU ({mode:?})"),
        Err(e) => eprintln!("{e}"),
    }
    if matches!(effective, Ok(Mode::Cpu)) && family == Family::Higgs {
        eprintln!(
            "Warning: Higgs CPU inference can take minutes per message and needs several GiB of system RAM. Choose Kokoro for faster notifications."
        );
    }
}

async fn estimate(cfg: &Config, pinned: Option<Family>) -> Option<Budget> {
    if cfg.backend == Mode::Cpu
        || (matches!(pinned, Some(Family::Kokoro | Family::Qwen))
            && cfg.device.is_none()
            && cfg.backend == Mode::Auto)
    {
        return None;
    }
    match Runtime::discover(cfg, cfg.backend).await {
        Ok(runtime) => verified_budget(&runtime),
        // A user-supplied engine may only support CPU even on a GPU host.
        Err(_) if cfg.engine.is_some() => None,
        Err(_) => hardware(cfg.device.as_deref()),
    }
}

fn ask_languages(cfg: &mut Config) -> Result<()> {
    eprintln!("Languages   {}", language::CHOICES);
    eprintln!("Higgs also  {}", language::HIGGS_CHOICES);
    loop {
        let answer = prompt(&format!(
            "Languages to speak, default first (e.g. en,ja) [{}]",
            cfg.languages.join(",")
        ))?;
        if answer.is_empty() {
            return Ok(());
        }
        let options = language::LanguageOptions {
            languages: answer.split(',').map(|s| s.trim().to_owned()).collect(),
            ..Default::default()
        };
        match cfg.configure_languages(&options) {
            Ok(()) => return Ok(()),
            Err(e) => eprintln!("{e}"),
        }
    }
}

fn ask_voices(cfg: &mut Config) -> Result<()> {
    for lang in cfg.languages.clone() {
        let Some(ids) = language::presets(&lang) else {
            continue;
        };
        eprintln!("{lang} voices   {ids}");
        loop {
            let voice = prompt(&format!("Voice for {lang} [{}]", cfg.voice_for(&lang)?))?;
            if voice.is_empty() {
                break;
            }
            if ids.split_whitespace().any(|id| id == voice) {
                cfg.configure_languages(&language::LanguageOptions {
                    language_voice: vec![format!("{lang}={voice}")],
                    ..Default::default()
                })?;
                break;
            }
            eprintln!("Choose a voice from the list above.");
        }
    }
    Ok(())
}

fn recorded_family(m: &Manifest, choice: Option<Choice>) -> Result<Option<Family>> {
    let Some(path) = &m.model else {
        return Ok(None);
    };
    if path.is_file()
        && let Some(family) = Family::detect(path)?
    {
        return Ok(Some(family));
    }
    // Legacy receipts lack a family. Only infer one for known catalog names.
    let family = m
        .model_family
        .or_else(|| match path.file_name()?.to_str()? {
            model::KOKORO_FILE | model::MULTILINGUAL_FILE => Some(Family::Kokoro),
            model::HIGGS_FILE => Some(Family::Higgs),
            model::QWEN_FILE => Some(Family::Qwen),
            _ => None,
        })
        .or_else(|| choice.and_then(Choice::family));
    ensure!(
        family.is_some() || matches!(choice, Some(Choice::Auto)),
        "cannot determine the model family for {}. Run setup with --model-family higgs or --model-family kokoro",
        path.display()
    );
    Ok(family)
}

pub async fn choose(m: &Manifest, o: &Options) -> Result<Plan> {
    let saved = desktop::saved(&m.paths)?;
    let saved_family = saved.as_ref().map(|c| c.model_family);
    let mut cfg = saved.unwrap_or_else(|| Config {
        model_family: Family::Higgs,
        qwen_speaker: None,
        kokoro_voice: crate::voices::kokoro_default(),
        languages: Vec::new(),
        kokoro_voices: Default::default(),
        backend: Mode::Auto,
        engine: None,
        cuda_engine: None,
        vulkan_engine: None,
        device: None,
        voice_dir: m.paths.data.join("voices/test"),
        model: PathBuf::new(),
    });
    cfg.configure_languages(&o.local.languages)?;
    if saved_family.is_none()
        && !o.common.yes
        && o.local.languages.languages.is_empty()
        && o.local.languages.add_language.is_empty()
    {
        ask_languages(&mut cfg)?;
    }
    if let Some(engine) = &o.local.engine {
        cfg.engine = Some(engine.canonicalize()?);
        cfg.cuda_engine = cfg.engine.clone();
        cfg.vulkan_engine = cfg.engine.clone();
    }
    let external = o.local.model.clone().or_else(|| {
        if o.common.models_dir.is_none() {
            variable("KIRIKA_MODEL")
        } else {
            None
        }
    });
    let detected = if let Some(path) = external.as_deref() {
        crate::doctor::model_file(path)?;
        Family::detect(path)?
    } else {
        None
    };
    let mut choice = o.local.model_family;
    let mut backend = o.local.inference.backend;
    let mut device = o.local.inference.device.clone();
    let prior_backend = cfg.backend;
    let prior_device = cfg.device.clone();
    // Repeating the current directory must not discard a custom filename or
    // a packaged Qwen speaker. Only redirect when the location changes.
    let previous = if cfg.model.as_os_str().is_empty() {
        m.model.as_ref()
    } else {
        Some(&cfg.model)
    };
    let new_directory = (o.common.models_dir.is_some() || variable("KIRIKA_MODELS_DIR").is_some())
        && previous.and_then(|p| p.parent()) != Some(&m.models_dir);
    let prior_family = if saved_family.is_some() || external.is_some() || new_directory {
        saved_family
    } else {
        recorded_family(m, choice)?
    };
    let ram = host_memory();
    loop {
        cfg.backend = prior_backend;
        cfg.device = prior_device.clone();
        cfg.apply_backend(backend, device.as_deref())?;
        let pinned = choice
            .and_then(Choice::family)
            .or(detected)
            .or_else(|| if choice.is_none() { prior_family } else { None });
        let budget = estimate(&cfg, pinned).await;
        let higgs_only = cfg
            .languages
            .iter()
            .any(|lang| language::presets(lang).is_none());
        let family = pinned.unwrap_or_else(|| {
            if higgs_only {
                Family::Higgs
            } else if !o.local.languages.language_voice.is_empty() {
                Family::Kokoro
            } else {
                recommend(cfg.backend, budget)
            }
        });
        cfg.model_family = family;
        let mut selected = external.clone().or_else(|| {
            if new_directory
                || prior_family != Some(family)
                || (cfg.qwen_speaker.is_some() && o.local.voice.is_some())
            {
                return None;
            }
            if !cfg.model.as_os_str().is_empty() {
                Some(cfg.model.clone())
            } else {
                m.model.clone()
            }
        });
        let mut spec = family.spec();
        if family == Family::Kokoro {
            let resources = selected
                .as_deref()
                .filter(|p| p.is_file())
                .map(model::has_unidic)
                .transpose()?
                .flatten();
            if cfg.needs_japanese() {
                if resources == Some(false)
                    || (external.is_none()
                        && selected.as_ref() == Some(&m.models_dir.join(model::KOKORO_FILE))
                        && resources.is_none())
                    || selected
                        .as_deref()
                        .is_some_and(|p| !p.exists() && p.ends_with(model::KOKORO_FILE))
                {
                    ensure!(
                        external.is_none(),
                        "The supplied Kokoro file lacks UniDic. Omit --model to download the multilingual version or supply a multilingual GGUF."
                    );
                    selected = None;
                }
                spec = &model::MULTILINGUAL;
            } else if resources == Some(true)
                || selected
                    .as_deref()
                    .is_some_and(|p| p.ends_with(model::MULTILINGUAL_FILE))
                || (selected.is_none()
                    && !m.models_dir.join(model::KOKORO_FILE).exists()
                    && m.models_dir.join(model::MULTILINGUAL_FILE).is_file())
            {
                spec = &model::MULTILINGUAL;
            }
        }
        let effective = cfg.backend.effective(family, cfg.device.as_deref());
        preview(
            family,
            spec,
            pinned.is_none() && !higgs_only && o.local.languages.language_voice.is_empty(),
            cfg.backend,
            &effective,
            budget,
            ram,
        );
        eprintln!("Languages   {}", cfg.languages.join(", "));
        if family == Family::Kokoro {
            language::advise_espeak(spec.file == model::MULTILINGUAL_FILE);
            for tag in &cfg.languages {
                if let Ok(id) = cfg.voice_for(tag) {
                    eprintln!("Voice       {tag} → {id}");
                }
            }
            if cfg.needs_japanese() {
                eprintln!(
                    "MeCab       {}",
                    if language::has_mecab() {
                        "available"
                    } else {
                        "download private library (205 KB, requires dpkg-deb)"
                    }
                );
            }
        }
        if let Err(error) = cfg.check_languages() {
            eprintln!("{error}");
        }
        if !o.common.yes {
            let input =
                prompt("Enter to keep, or change [languages/voices/model/hardware/device/detect]")?;
            match input.as_str() {
                "" => {}
                "languages" => {
                    ask_languages(&mut cfg)?;
                    continue;
                }
                "voices" => {
                    if family == Family::Kokoro {
                        ask_voices(&mut cfg)?;
                    } else {
                        eprintln!("Use --voice to select an existing reference for all languages.");
                    }
                    continue;
                }
                "model" => {
                    choice = Some(
                        Choice::from_str(&prompt("Model [auto/higgs/kokoro/qwen3-tts]")?, true)
                            .map_err(anyhow::Error::msg)?,
                    );
                    continue;
                }
                "hardware" => {
                    backend = Some(
                        Mode::from_str(&prompt("Hardware [auto/cpu/gpu/cuda/vulkan]")?, true)
                            .map_err(anyhow::Error::msg)?,
                    );
                    if backend == Some(Mode::Cpu) {
                        device = None;
                    }
                    continue;
                }
                "device" => {
                    device = Some(prompt("GPU name, PCI address or auto")?);
                    continue;
                }
                "detect" => {
                    choice = Some(Choice::Auto);
                    backend = Some(Mode::Auto);
                    device = Some("auto".into());
                    continue;
                }
                _ => {
                    eprintln!("Unknown choice");
                    continue;
                }
            }
        }
        if family != Family::Qwen
            || selected.as_ref() != Some(&cfg.model)
            || o.local.voice.is_some()
        {
            cfg.qwen_speaker = None;
        }
        if let Some(name) = &o.local.voice {
            ensure!(family != Family::Kokoro, "use --language-voice for Kokoro");
            cfg.select_voice(name, false)?;
        }
        if family == Family::Qwen && cfg.qwen_speaker.is_none() {
            crate::voices::Reference::load(&cfg.voice_dir)
                .context("Qwen3 Base needs a reference. Run kirika voices import NAME --source PATH, then setup --model-family qwen3-tts --voice NAME")?;
        }
        cfg.check_languages()?;
        ensure!(
            family == Family::Kokoro || o.local.languages.language_voice.is_empty(),
            "--language-voice requires --model-family kokoro"
        );
        if cfg.needs_japanese() {
            language::check_mecab_download()?;
        }
        let mode = effective?;
        if mode == Mode::Cpu
            && let Some(mib) = ram
            && mib.saturating_mul(1 << 20) < spec.size
        {
            eprintln!("Warning: available RAM is smaller than the model file.");
        }
        if mode == Mode::Cpu && ram.is_some_and(|n| n < 2048) {
            eprintln!(
                "Warning: less than 2 GiB RAM available. Close other applications before synthesis."
            );
        }
        if let Some(path) = external.as_deref() {
            ensure!(
                detected.is_some()
                    || choice.and_then(Choice::family).is_some()
                    || path == cfg.model,
                "unrecognized GGUF metadata. Specify --model-family higgs, kokoro or qwen3-tts"
            );
            family.check(path)?;
        }
        let path = selected
            .clone()
            .unwrap_or_else(|| m.models_dir.join(spec.file));
        if path.is_file() {
            eprintln!("Using       {}", path.display());
        } else {
            eprintln!(
                "Weights     {} MB • {}",
                spec.size.div_ceil(1_000_000),
                spec.license
            );
        }
        return Ok(Plan {
            interactive: !o.common.yes,
            cfg,
            selected,
            spec,
            recommended: pinned.is_none() && !higgs_only,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_external_weights_need_a_known_family() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut m = Manifest::fresh(crate::paths::Paths::at(Some(dir.path().into()))?)?;
        let path = dir.path().join("custom.gguf");
        fs::write(&path, b"GGUF")?;
        m.model = Some(path);
        assert!(recorded_family(&m, None).is_err());
        assert_eq!(
            recorded_family(&m, Some(Choice::Kokoro))?,
            Some(Family::Kokoro)
        );
        m.model_family = Some(Family::Kokoro);
        assert_eq!(recorded_family(&m, None)?, Some(Family::Kokoro));
        Ok(())
    }

    #[test]
    fn recommend_by_dedicated_capacity_and_availability() {
        for (total, free) in [
            (4096, 4096),
            (6144, 6144),
            (8191, 7000),
            (8192, 6143),
            (12288, 4000),
            (8192, 9000),
        ] {
            assert_eq!(
                recommend(Mode::Auto, Some(Budget { total, free })),
                Family::Kokoro
            );
        }
        let gpu = Some(Budget {
            total: 8192,
            free: 6144,
        });
        assert_eq!(recommend(Mode::Auto, gpu), Family::Higgs);
        assert_eq!(recommend(Mode::Auto, None), Family::Kokoro);
        assert_eq!(recommend(Mode::Cpu, gpu), Family::Kokoro);
    }

    #[tokio::test]
    async fn shared_vulkan_memory_does_not_qualify_as_dedicated_vram() -> Result<()> {
        let mut runtime = crate::backend::tests::test_runtime().await;
        runtime.backend = crate::backend::Backend::Vulkan;
        runtime.device = serde_json::from_value(serde_json::json!({
            "backend": "vulkan", "type": "igpu", "name": "Vulkan0", "index": 0,
            "description": "NVIDIA integrated graphics",
            "memory": {"total_bytes": 32_u64 << 30, "free_bytes": 16_u64 << 30}
        }))?;
        assert!(verified_budget(&runtime).is_none());
        Ok(())
    }

    #[tokio::test]
    async fn adding_japanese_upgrades_only_the_compact_model() -> Result<()> {
        use crate::{Action, Cli, paths::Paths};
        use clap::Parser;
        let dir = tempfile::tempdir()?;
        let m = Manifest::fresh(Paths::at(Some(dir.path().into()))?)?;
        let compact = dir.path().join("custom.gguf");
        fs::write(&compact, b"GGUF mock resource paths g2p/ja.json")?;
        fs::create_dir_all(&m.paths.config)?;
        fs::write(
            m.paths.config.join("config.toml"),
            format!(
                r#"
            model_family="kokoro"
            kokoro_voice="af_bella"
            voice_dir="/unused"
            model={compact:?}
            backend="cpu"
        "#
            ),
        )?;
        let run = async |args: &[&str]| -> Result<Plan> {
            let cli = Cli::try_parse_from(
                ["kirika", "setup", "--yes"]
                    .into_iter()
                    .chain(args.iter().copied()),
            )?;
            let Action::Setup(o) = cli.command else {
                unreachable!()
            };
            choose(&m, &(*o).into()).await
        };
        let plan = run(&["--add-language", "es"]).await?;
        assert_eq!(plan.selected.as_ref(), Some(&compact));
        assert_eq!(plan.spec.file, model::KOKORO_FILE);
        assert!(
            run(&[
                "--add-language",
                "ja",
                "--model-family",
                "kokoro",
                "--model",
                compact.to_str().unwrap()
            ])
            .await
            .is_err()
        );
        assert!(run(&["--languages", "ko"]).await.is_err());
        assert!(run(&["--language-voice", "ja=af_heart"]).await.is_err());
        assert!(run(&["--languages", "xx"]).await.is_err());
        if language::check_mecab_download().is_ok() {
            let plan = run(&["--add-language", "ja"]).await?;
            assert!(plan.selected.is_none());
            assert_eq!(plan.spec.file, model::MULTILINGUAL_FILE);
            assert_eq!(plan.cfg.backend, Mode::Cpu);
            assert_eq!(plan.cfg.kokoro_voice, "af_bella");
            assert_eq!(plan.cfg.languages, ["en-us", "ja"]);
            assert_eq!(plan.cfg.voice_for("ja")?, "jf_alpha");
            assert!(compact.exists());
        }
        Ok(())
    }

    #[tokio::test]
    async fn preview_uses_the_actual_worker_and_preserves_saved_choices() -> Result<()> {
        use crate::{Action, Cli, paths::Paths};
        use clap::Parser;
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let m = Manifest::fresh(Paths::at(Some(root.into()))?)?;
        let worker = root.join("fake-worker");
        let run = async |args: &[&str]| -> Result<Plan> {
            let cli = Cli::try_parse_from(
                [
                    "kirika",
                    "setup",
                    "--yes",
                    "--engine",
                    worker.to_str().unwrap(),
                    "--models-dir",
                    root.to_str().unwrap(),
                ]
                .into_iter()
                .chain(args.iter().copied()),
            )?;
            let Action::Setup(o) = cli.command else {
                unreachable!()
            };
            choose(&m, &(*o).into()).await
        };
        for (gib, expected) in [(4, Family::Kokoro), (12, Family::Higgs)] {
            let inventory = serde_json::json!({"devices":[{"backend":"cuda","type":"gpu","description":"NVIDIA","name":"CUDA0","index":0,"memory":{"total_bytes":(gib as u64)<<30,"free_bytes":(gib as u64)<<30}}]});
            fs::write(
                &worker,
                format!(
                    "#!/bin/sh\nif [ \"$1\" = --version ]; then echo backends:cuda; else echo '{inventory}'; fi\n"
                ),
            )?;
            fs::set_permissions(&worker, fs::Permissions::from_mode(0o700))?;
            let plan = run(&[]).await?;
            assert_eq!(plan.cfg.model_family, expected);
            assert!(plan.recommended);
            let gpu = run(&["--backend", "gpu"]).await?;
            assert_eq!(gpu.cfg.model_family, expected);
            assert_eq!(gpu.cfg.backend, Mode::Gpu);
        }
        let cpu = run(&["--backend", "cpu"]).await?;
        assert_eq!(cpu.cfg.model_family, Family::Kokoro);
        fs::create_dir_all(&m.paths.config)?;
        fs::write(
            m.paths.config.join("config.toml"),
            toml::to_string(&cpu.cfg)?,
        )?;
        let kept = run(&[]).await?;
        assert_eq!(kept.cfg.model_family, Family::Kokoro);
        assert_eq!(kept.cfg.backend, Mode::Cpu);
        assert!(!kept.recommended);
        let reset = run(&["--model-family", "auto", "--backend", "auto"]).await?;
        assert_eq!(reset.cfg.model_family, Family::Higgs);
        assert!(
            run(&["--backend", "cpu", "--device", "CUDA0"])
                .await
                .is_err()
        );
        Ok(())
    }
}
