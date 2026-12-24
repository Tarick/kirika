use super::*;
use crate::{
    Config, Family,
    backend::{Mode, Runtime},
    language, model,
};
use std::os::unix::fs::MetadataExt;

const AUDIO: &str = "https://github.com/0xShug0/audio.cpp/releases/download/v0.9.8-mr3-acemusic/audio-v0.9.8-mr3-acemusic";
const WEIGHTS: &str = "https://huggingface.co/audio-cpp/audio.cpp-gguf/resolve/3992b70f14da9eea86d85097c0105619177096c2";

fn space(dir: &Path, needed: u64) -> Result<()> {
    let stat = rustix::fs::statvfs(dir)?;
    let free = stat.f_bavail.saturating_mul(stat.f_frsize);
    eprintln!(
        "{} • {} MiB available, {} MiB required",
        dir.display(),
        free >> 20,
        needed >> 20
    );
    ensure!(
        free >= needed,
        "insufficient free space at {}",
        dir.display()
    );
    Ok(())
}

fn download(m: &mut Manifest, path: &Path, url: &str, expected: &str, size: u64) -> Result<()> {
    // Record incomplete transfers, too. An interrupted file can be resumed
    // without adopting an unrelated file that happened to have the same name.
    if absent(path)? {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(path)?;
        m.record(path, Kind::Partial)?;
        m.save()?;
    }
    let entry = m
        .files
        .get(path)
        .filter(|e| e.kind == Kind::Partial)
        .context("untracked partial download, please move it aside")?;
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_file()
            && meta.nlink() == 1
            && meta.uid() == rustix::process::geteuid().as_raw()
            && meta.mode() & 0o077 == 0
            && entry.same_file(&meta),
        "unsafe partial download"
    );
    if meta.len() > 0 && hash(path)? == expected {
        m.record(path, Kind::Partial)?;
        m.save()?;
        return Ok(());
    }
    if size != 0 {
        space(path.parent().unwrap(), size.saturating_sub(meta.len()))?;
    }
    let result = checked(
        Command::new("curl")
            .args([
                "-q",
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "-fL",
                "--retry",
                "4",
                "--retry-all-errors",
                "--connect-timeout",
                "30",
                "--speed-limit",
                "2048",
                "--speed-time",
                "60",
                "-C",
                "-",
                "-o",
            ])
            .arg(path)
            .arg(url),
    )
    .with_context(|| {
        format!(
            "download interrupted, rerun setup to resume {}",
            path.display()
        )
    });
    ensure!(
        entry.same_file(&path.symlink_metadata()?),
        "partial download replaced"
    );
    m.record(path, Kind::Partial)?;
    m.save()?;
    result?;
    ensure!(
        m.files[path].digest == expected,
        "checksum mismatch, move aside {} and retry",
        path.display()
    );
    Ok(())
}

// Publish only files extracted into our private staging directory. During
// repair an existing file must match its receipt, even inside a managed tree.
fn publish(m: &mut Manifest, stage: &Path, dest: &Path, kind: Kind) -> Result<()> {
    m.mkdir(dest)?;
    for file in fs::read_dir(stage)? {
        let file = file?;
        let target = dest.join(file.file_name());
        if file.file_type()?.is_dir() {
            publish(m, &file.path(), &target, kind)?;
        } else if absent(&target)? {
            use rustix::fs::{CWD, RenameFlags, renameat_with};
            renameat_with(CWD, file.path(), CWD, &target, RenameFlags::NOREPLACE)?;
            m.record(&target, kind)?;
            m.save()?;
        } else {
            m.may_replace(&target, kind)?;
        }
    }
    Ok(())
}

fn ready(m: &Manifest, dir: &Path, entry: &str, kind: Kind) -> Result<bool> {
    let mut complete = m.files.contains_key(&dir.join(entry));
    for (p, e) in &m.files {
        if e.kind == kind && p.starts_with(dir) {
            if absent(p)? {
                complete = false;
            } else {
                e.check(p)?;
            }
        }
    }
    Ok(complete)
}

fn unpack(archive: &Path, dir: &Path, files: &[&str]) -> Result<()> {
    checked(
        Command::new("tar")
            .arg("-xzf")
            .arg(archive)
            .arg("-C")
            .arg(dir)
            .args(files),
    )
}

fn worker(m: &mut Manifest, cuda: bool, family: Family) -> Result<PathBuf> {
    ensure!(
        cfg!(all(target_arch = "x86_64", target_os = "linux")),
        "automatic workers require Linux x86-64, specify --engine for another platform"
    );
    let name = if cuda { "cuda" } else { "vulkan" };
    let dest = m.paths.data.join("engines").join(name);
    let exe = dest.join("audiocpp_server");
    if ready(m, &dest, "audiocpp_server", Kind::Worker)?
        && m.files
            .contains_key(&dest.join("model_specs/kokoro_tts.json"))
        && (family != Family::Qwen
            || (m
                .files
                .contains_key(&dest.join("model_specs/qwen3_tts.json"))
                && (cuda || m.files.contains_key(&dest.join("audiocpp_gguf")))))
    {
        return Ok(exe);
    }
    let data = m.paths.data.clone();
    m.mkdir(&data)?;
    let temp = tempfile::tempdir_in(&data)?;
    let stage = temp.path().join("worker");
    fs::create_dir(&stage)?;
    let downloads = m.paths.cache.join("downloads");
    m.mkdir(&downloads)?;
    let need = if cuda { 2_300_000_000 } else { 250_000_000 };
    let archives_size = if cuda { 1_300_000_000 } else { 100_000_000 };
    if data.metadata()?.dev() == downloads.metadata()?.dev() {
        space(&data, need + archives_size)?;
    } else {
        space(&data, need)?;
        space(&downloads, archives_size)?;
    }
    let mut archives = Vec::new();
    let mut fetch = |key: &str, url: String, sum: &str| -> Result<PathBuf> {
        let file = downloads.join(format!("{}-{key}.part", m.installation_id));
        download(m, &file, &url, sum, 0)?;
        archives.push(file.clone());
        Ok(file)
    };
    eprintln!("Preparing {name} worker");
    let mut files = vec![
        "./audiocpp_server",
        "./LICENSE",
        "./model_specs/higgs_audio_tts.json",
        "./model_specs/kokoro_tts.json",
    ];
    if family == Family::Qwen {
        files.push("./model_specs/qwen3_tts.json");
    }
    if cuda {
        let worker = fetch(
            "cuda",
            format!("{AUDIO}-bin-ubuntu-x64-cuda12.8-colab.tar.gz"),
            "509b75baeb8473c02f117c2dcf58433f8c44f9097e16834b99bf6ca64fd9a7e7",
        )?;
        unpack(&worker, &stage, &files)?;
        let lib = stage.join("lib");
        fs::create_dir(&lib)?;
        let runtime = fetch(
            "cudart",
            format!("{AUDIO}-cudart-ubuntu-x64-cuda12.8.tar.gz"),
            "ab412d36cfb21870f3876ae11942e634bc3e581dbfe68a2be08bd47528a58ad2",
        )?;
        unpack(&runtime, &lib, &[])?;
        let pkg=fetch(
            "nccl",
            "https://developer.download.nvidia.com/compute/cuda/repos/ubuntu2404/x86_64/libnccl2_2.25.1-1+cuda12.8_amd64.deb".into(),
            "6f5e4ae46de66133bc9699338b5a60871f3e42e0ad1601563a7612d96812eb3f",
        )?;
        let extracted = temp.path().join("nccl");
        checked(Command::new("dpkg-deb").arg("-x").arg(pkg).arg(&extracted))?;
        for file in ["libnccl.so.2.25.1", "libnccl.so.2"] {
            fs::rename(
                extracted.join("usr/lib/x86_64-linux-gnu").join(file),
                lib.join(file),
            )?;
        }
    } else {
        let worker = fetch(
            "vulkan",
            format!("{AUDIO}-bin-ubuntu-x64-vulkan-portable.tar.gz"),
            "fb6d918539859dd72f61f8b1db73ba10cf171e75524cefb8a17863a35a75bf4d",
        )?;
        if family == Family::Qwen {
            files.push("./audiocpp_gguf");
        }
        files.insert(0, "--wildcards");
        files.push("./libggml*.so*");
        unpack(&worker, &stage, &files)?;
    }
    publish(m, &stage, &dest, Kind::Worker)?;
    for archive in archives {
        m.files[&archive].remove(&archive)?;
        m.files.remove(&archive);
    }
    m.save()?;
    Ok(exe)
}

fn importer(m: &mut Manifest) -> Result<()> {
    let dest = m.paths.data.join("import");
    if ready(m, &dest, "model.int8.onnx", Kind::Import)? {
        return Ok(());
    }
    let data = m.paths.data.clone();
    m.mkdir(&data)?;
    space(&data, 700_000_000)?;
    let stage = tempfile::tempdir_in(&data)?;
    checked(
        Command::new("bash")
            .arg("-c")
            .arg(include_str!("../../scripts/setup-import.sh"))
            .arg("setup-import.sh")
            .arg(stage.path()),
    )?;
    publish(m, stage.path(), &dest, Kind::Import)
}

// Keep the Japanese runtime private to this installation. Never install a
// system package or modify the library search path of the shell.
fn mecab(m: &mut Manifest) -> Result<()> {
    let data = m.paths.data.clone();
    let library = data.join(language::MECAB);
    let dest = library.parent().unwrap();
    if ready(m, dest, "libmecab.so.2", Kind::Worker)?
        || (!m.files.keys().any(|p| p.starts_with(dest)) && language::has_mecab())
    {
        return Ok(());
    }
    language::check_mecab_download()?;
    let downloads = m.paths.cache.join("downloads");
    m.mkdir(&downloads)?;
    let archive = downloads.join(format!("{}-mecab.part", m.installation_id));
    download(
        m,
        &archive,
        "https://archive.ubuntu.com/ubuntu/pool/main/m/mecab/libmecab2_0.996-15.1build4_amd64.deb",
        "874c7edd552e2532a46729749bbda2bd8b0f06da4d245f26ee82932b940ed8cf",
        205_152,
    )
    .context("download MeCab or install libmecab2 and retry")?;
    m.mkdir(&data)?;
    let temp = tempfile::tempdir_in(&data)?;
    let extracted = temp.path().join("package");
    checked(
        Command::new("dpkg-deb")
            .arg("-x")
            .arg(&archive)
            .arg(&extracted),
    )?;
    let stage = temp.path().join("mecab");
    fs::create_dir(&stage)?;
    fs::rename(
        extracted.join("usr/lib/x86_64-linux-gnu/libmecab.so.2.0.0"),
        stage.join("libmecab.so.2"),
    )?;
    fs::rename(
        extracted.join("usr/share/doc/libmecab2/copyright"),
        stage.join("copyright"),
    )?;
    publish(m, &stage, dest, Kind::Worker)?;
    m.files[&archive].remove(&archive)?;
    m.files.remove(&archive);
    m.save()
}

fn weights(
    m: &mut Manifest,
    selected: Option<PathBuf>,
    family: Family,
    spec: &model::Model,
) -> Result<PathBuf> {
    let dir = m.models_dir.clone();
    let path = dir.join(spec.file);
    if let Some(existing) = selected
        && (existing != path || !absent(&existing)?)
    {
        crate::doctor::model_file(&existing)?;
        family.check(&existing)?;
        if let Some(e) = m.files.get(&existing) {
            e.check(&existing)?;
        }
        return Ok(existing.canonicalize()?);
    }
    m.mkdir(&dir)?;
    if !absent(&path)? {
        ensure!(
            hash(&path)? == spec.sha256,
            "{} does not match the pinned weights, refusing to overwrite",
            path.display()
        );
    } else {
        // Preserve the old Higgs partial path so interrupted upgrades resume safely.
        let suffix = if spec.file == MULTILINGUAL_FILE {
            "-multilingual"
        } else if family == Family::Kokoro {
            "-kokoro"
        } else if family == Family::Qwen {
            "-qwen"
        } else {
            ""
        };
        let part = dir.join(format!(".kirika-{}{suffix}.part", m.installation_id));
        download(
            m,
            &part,
            &format!("{WEIGHTS}/{}/{}", spec.directory, spec.file),
            spec.sha256,
            spec.size,
        )?;
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        renameat_with(CWD, &part, CWD, &path, RenameFlags::NOREPLACE)?;
        m.files.remove(&part);
        m.record(&path, Kind::Model)?;
        m.save()?;
    }
    Ok(path)
}

pub fn saved(p: &Paths) -> Result<Option<Config>> {
    let file = p.config.join("config.toml");
    if absent(&file)? {
        return Ok(None);
    }
    Ok(Some(toml::from_str(&fs::read_to_string(file)?)?))
}

pub async fn prepare(m: &mut Manifest, plan: selection::Plan) -> Result<Config> {
    let _worker = worker_lock(&m.paths)?;
    let selection::Plan {
        mut cfg,
        mut selected,
        mut spec,
        recommended,
        interactive,
    } = plan;
    let mode = cfg
        .backend
        .effective(cfg.model_family, cfg.device.as_deref())?;
    let auto_gpu = matches!(mode, Mode::Auto | Mode::Gpu);
    if !m.headless {
        checked(Command::new("pw-play").arg("--version"))?;
        checked(
            crate::process::pipewire_child("wpctl")
                .as_std_mut()
                .args(["inspect", "@DEFAULT_AUDIO_SINK@"])
                .stdout(std::process::Stdio::null()),
        )
        .context("no active PipeWire sink, use --headless for a server")?;
    }
    if cfg.engine.is_none() {
        let want_cuda = mode == Mode::Cuda
            || auto_gpu
                && Command::new("nvidia-smi")
                    .arg("-L")
                    .output()
                    .is_ok_and(|o| o.status.success() && !o.stdout.is_empty());
        for cuda in [true, false] {
            if (cuda && !want_cuda) || (!cuda && mode == Mode::Cuda) {
                continue;
            }
            let slot = if cuda {
                &mut cfg.cuda_engine
            } else {
                &mut cfg.vulkan_engine
            };
            // A regular uninstall keeps config.toml but drops the worker
            // receipts. Restore missing managed paths on reinstall.
            let expected = m
                .paths
                .data
                .join("engines")
                .join(if cuda { "cuda" } else { "vulkan" })
                .join("audiocpp_server");
            if slot
                .as_ref()
                .is_none_or(|p| m.files.contains_key(p) || p == &expected && !p.exists())
            {
                match worker(m, cuda, cfg.model_family) {
                    Ok(path) => *slot = Some(path),
                    Err(e) if auto_gpu && slot.is_none() => {
                        eprintln!(
                            "{} worker unavailable ({e:#})",
                            if cuda { "CUDA" } else { "Vulkan" }
                        );
                    }
                    Err(e) => return Err(e),
                }
            }
        }
    }
    ensure!(
        cfg.engine.is_some() || cfg.cuda_engine.is_some() || cfg.vulkan_engine.is_some(),
        "no worker could be installed, see the download errors above"
    );
    // Probe real hardware before paying the cost of the model download.
    let runtime = Runtime::resolve(&cfg).await?;
    if mode != Mode::Cpu {
        let budget = selection::verified_budget(&runtime);
        if recommended
            && cfg.model_family == Family::Higgs
            && selection::recommend(mode, budget) != Family::Higgs
        {
            cfg.model_family = Family::Kokoro;
            cfg.check_languages()?;
            let light = if cfg.needs_japanese() {
                language::check_mecab_download()?;
                eprintln!("Japanese also needs MeCab (205 KB if missing).");
                &model::MULTILINGUAL
            } else {
                Family::Kokoro.spec()
            };
            eprintln!("The verified GPU no longer meets the Higgs recommendation.");
            ensure!(
                interactive
                    && confirm(&format!(
                        "Switch to {} ({} MB if downloaded, {})?",
                        light.description,
                        light.size.div_ceil(1_000_000),
                        light.license
                    ))?,
                "Rerun setup or choose --model-family kokoro --backend cpu"
            );
            spec = light;
            selected = None;
            Runtime::resolve(&cfg).await?;
        } else if let Some(memory) = budget {
            ensure!(
                selected.is_some() || memory.total.saturating_mul(1 << 20) >= spec.size,
                "insufficient VRAM for {} ({} MiB). Try --model-family kokoro --backend cpu",
                cfg.model_family.spec().id,
                memory.total
            );
            if cfg.model_family == Family::Higgs
                && selection::recommend(mode, budget) != Family::Higgs
            {
                eprintln!("Warning: Higgs may not fit ({} MiB free)", memory.free);
            }
        } else {
            eprintln!(
                "Warning: cannot verify dedicated GPU memory. Synthesis will be tested during initialization."
            );
        }
    }
    if cfg.needs_japanese() {
        mecab(m)?;
    }
    cfg.model = weights(m, selected, cfg.model_family, spec)?;
    if m.with_import {
        importer(m)?;
    }
    for dir in [
        m.paths.config.clone(),
        m.paths.logs.clone(),
        m.paths.data.join("voices"),
        m.paths.cache.join("errors"),
    ] {
        m.mkdir(&dir)?;
    }
    m.save()?;
    Ok(cfg)
}

pub fn initialize(m: &Manifest, cfg: &Config) -> Result<()> {
    let child = || {
        let mut cmd = Command::new(&m.paths.executable);
        cmd.env_remove("KIRIKA_MODEL")
            .env_remove("KIRIKA_MODELS_DIR");
        if let Some(home) = &m.paths.home {
            cmd.arg("--home").arg(home);
        }
        cmd
    };
    let mut init = child();
    init.arg("init")
        .arg("--check-installation")
        .arg(if m.headless { "headless" } else { "desktop" })
        .arg("--languages")
        .arg(cfg.languages.join(","))
        .arg("--model-family")
        .arg(cfg.model_family.spec().id)
        .arg("--model")
        .arg(&cfg.model)
        .arg("--backend")
        .arg(match cfg.backend {
            Mode::Auto => "auto",
            Mode::Cpu => "cpu",
            Mode::Gpu => "gpu",
            Mode::Cuda => "cuda",
            Mode::Vulkan => "vulkan",
        })
        .arg("--device")
        .arg(cfg.device.as_deref().unwrap_or("auto"));
    if cfg.model_family == Family::Kokoro {
        for lang in &cfg.languages {
            init.arg("--language-voice")
                .arg(format!("{lang}={}", cfg.voice_for(lang)?));
        }
    }
    if let Some(speaker) = &cfg.qwen_speaker {
        init.arg("--speaker").arg(speaker);
    } else if matches!(cfg.model_family, Family::Qwen | Family::Higgs)
        && cfg.voice_dir.parent() == Some(m.paths.data.join("voices").as_path())
        && let Some(name) = cfg.voice_dir.file_name().and_then(|s| s.to_str())
        && crate::speech::voice_name(name).is_ok()
    {
        init.arg("--voice").arg(name);
    }
    for (key, value) in [
        ("--engine", &cfg.engine),
        ("--cuda-engine", &cfg.cuda_engine),
        ("--vulkan-engine", &cfg.vulkan_engine),
    ] {
        if let Some(path) = value {
            init.arg(key).arg(path);
        }
    }
    checked(&mut init).context("initialize and validate local speech")
}
