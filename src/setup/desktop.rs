use super::*;
use crate::{
    Config,
    backend::{Mode, Runtime},
};
use std::os::unix::fs::MetadataExt;

const AUDIO: &str = "https://github.com/0xShug0/audio.cpp/releases/download/v0.9.8-mr3-acemusic/audio-v0.9.8-mr3-acemusic";
const WEIGHTS: &str = "https://huggingface.co/audio-cpp/audio.cpp-gguf/resolve/3992b70f14da9eea86d85097c0105619177096c2/Higgs-Audio-v3-TTS-4B-GGUF";
const WEIGHTS_HASH: &str = "cfa5cc01adcd199dfcf1baf0f610aa474cda83418fd1802aa6defa82d956a0e4";
const WEIGHTS_SIZE: u64 = 5_095_359_136;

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

fn worker(m: &mut Manifest, cuda: bool) -> Result<PathBuf> {
    ensure!(
        cfg!(all(target_arch = "x86_64", target_os = "linux")),
        "automatic workers require Linux x86-64, specify --engine for another platform"
    );
    let name = if cuda { "cuda" } else { "vulkan" };
    let dest = m.paths.data.join("engines").join(name);
    let exe = dest.join("audiocpp_server");
    if ready(m, &dest, "audiocpp_server", Kind::Worker)? {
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
    let files = [
        "./audiocpp_server",
        "./LICENSE",
        "./model_specs/higgs_audio_tts.json",
    ];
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
        unpack(
            &worker,
            &stage,
            &[
                "--wildcards",
                files[0],
                files[1],
                files[2],
                "./libggml*.so*",
            ],
        )?;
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

fn weights(m: &mut Manifest, selected: Option<PathBuf>) -> Result<PathBuf> {
    let dir = m.models_dir.clone();
    let path = dir.join(MODEL);
    if let Some(existing) = selected
        && (existing != path || !absent(&existing)?)
    {
        crate::doctor::model_file(&existing)?;
        if let Some(e) = m.files.get(&existing) {
            e.check(&existing)?;
        }
        return Ok(existing.canonicalize()?);
    }
    m.mkdir(&dir)?;
    if !absent(&path)? {
        ensure!(
            hash(&path)? == WEIGHTS_HASH,
            "{} does not match the pinned weights, refusing to overwrite",
            path.display()
        );
    } else {
        let part = dir.join(format!(".kirika-{}.part", m.installation_id));
        download(
            m,
            &part,
            &format!("{WEIGHTS}/{MODEL}"),
            WEIGHTS_HASH,
            WEIGHTS_SIZE,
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

pub async fn prepare(m: &mut Manifest, cli: &Cli) -> Result<Config> {
    let Action::Setup(o) = &cli.command else {
        unreachable!()
    };
    let _worker = worker_lock(&m.paths)?;
    let saved = saved(&m.paths)?;
    let mut cfg = saved.unwrap_or_else(|| Config {
        backend: Mode::Auto,
        engine: None,
        cuda_engine: None,
        vulkan_engine: None,
        device: None,
        voice_dir: m.paths.data.join("voices/test"),
        model: PathBuf::new(),
    });
    if let Some(mode) = cli.backend {
        cfg.backend = mode;
    }
    if let Some(d) = &cli.device {
        cfg.device = (d != "auto").then(|| d.clone());
    }
    let explicit = o.model.clone().or_else(|| {
        if o.models_dir.is_none() {
            variable("KIRIKA_MODEL")
        } else {
            None
        }
    });
    let selected = if let Some(path) = explicit {
        crate::doctor::model_file(&path)?;
        Some(path)
    } else if o.models_dir.is_some() || variable("KIRIKA_MODELS_DIR").is_some() {
        None
    } else if !cfg.model.as_os_str().is_empty() {
        Some(cfg.model.clone())
    } else {
        m.model.clone()
    };
    if !m.headless {
        checked(Command::new("pw-play").arg("--version"))?;
        checked(
            Command::new("wpctl")
                .args(["inspect", "@DEFAULT_AUDIO_SINK@"])
                .stdout(std::process::Stdio::null()),
        )
        .context("no active PipeWire sink, use --headless for a server")?;
    }
    if let Some(path) = &o.engine {
        cfg.engine = Some(path.canonicalize()?);
        cfg.cuda_engine = cfg.engine.clone();
        cfg.vulkan_engine = cfg.engine.clone();
    }
    if cfg.engine.is_none() {
        let nvidia = Command::new("nvidia-smi")
            .arg("-L")
            .output()
            .is_ok_and(|o| o.status.success() && !o.stdout.is_empty());
        let want_cuda = cfg.backend == Mode::Cuda || cfg.backend == Mode::Auto && nvidia;
        for cuda in [true, false] {
            if (cuda && !want_cuda) || (!cuda && cfg.backend == Mode::Cuda) {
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
                match worker(m, cuda) {
                    Ok(path) => *slot = Some(path),
                    Err(e) if cfg.backend == Mode::Auto && slot.is_none() => {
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
    if runtime.device.nvidia()
        && let Some(pci) = &runtime.device.pci_bus_id
        && let Ok(out) = Command::new("nvidia-smi")
            .args([
                "-i",
                pci,
                "--query-gpu=memory.total",
                "--format=csv,noheader,nounits",
            ])
            .output()
        && out.status.success()
        && let Ok(mib) = String::from_utf8_lossy(&out.stdout).trim().parse::<u64>()
    {
        ensure!(
            mib * 1_048_576 >= WEIGHTS_SIZE || selected.is_some(),
            "insufficient VRAM for Q8 ({mib} MiB)"
        );
        if mib < 6144 {
            eprintln!("Warning: only {mib} MiB of VRAM, the Q8 model may not fit");
        }
    }
    cfg.model = weights(m, selected)?;
    m.model = Some(cfg.model.clone());
    m.save()?;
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

pub fn initialize(m: &Manifest, cfg: Config) -> Result<()> {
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
        .arg("--model")
        .arg(&cfg.model)
        .arg("--backend")
        .arg(match cfg.backend {
            Mode::Auto => "auto",
            Mode::Cuda => "cuda",
            Mode::Vulkan => "vulkan",
        })
        .arg("--device")
        .arg(cfg.device.as_deref().unwrap_or("auto"));
    for (key, value) in [
        ("--engine", &cfg.engine),
        ("--cuda-engine", &cfg.cuda_engine),
        ("--vulkan-engine", &cfg.vulkan_engine),
    ] {
        if let Some(path) = value {
            init.arg(key).arg(path);
        }
    }
    checked(&mut init).context("initialize local voice")?;
    let mut doctor = child();
    doctor.args(["doctor", "--local-only"]);
    if m.headless {
        doctor.arg("--headless");
    }
    checked(&mut doctor)
}
