use super::*;
use crate::{
    Config, Family,
    backend::{Mode, Runtime},
    language, model,
};
use std::os::unix::fs::MetadataExt;

const AUDIO_TAG: &str = "v0.9.9";
const WORKER_VERSION: &str = ".audio.cpp-version";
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

// Only replace worker files that still match their installation receipt.
fn publish_file(m: &mut Manifest, source: &Path, target: &Path, kind: Kind) -> Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    if absent(target)? {
        renameat_with(CWD, source, CWD, target, RenameFlags::NOREPLACE)?;
    } else {
        m.may_replace(target, kind)?;
        if kind != Kind::Worker {
            return Ok(());
        }
        fs::rename(source, target)?;
    }
    m.record(target, kind)?;
    m.save()
}

fn publish(m: &mut Manifest, stage: &Path, dest: &Path, kind: Kind) -> Result<()> {
    m.mkdir(dest)?;
    for file in fs::read_dir(stage)? {
        let file = file?;
        let target = dest.join(file.file_name());
        if file.file_type()?.is_dir() {
            publish(m, &file.path(), &target, kind)?;
        } else {
            publish_file(m, &file.path(), &target, kind)?;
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

#[derive(Debug, Default, PartialEq)]
struct WorkerDownloads {
    worker: bool,
    runtime: bool,
    nccl: bool,
}

// A CUDA install has three separate archives. Adding a model spec or
// restoring one library should not fetch the other archives again.
fn worker_downloads(m: &Manifest, dest: &Path, cuda: bool, qwen: bool) -> Result<WorkerDownloads> {
    let version = dest.join(WORKER_VERSION);
    let mut need = WorkerDownloads::default();
    for (path, entry) in &m.files {
        if entry.kind != Kind::Worker || !path.starts_with(dest) {
            continue;
        }
        if !absent(path)? {
            entry.check(path)?;
        } else if cuda && path.starts_with(dest.join("lib")) {
            if path.ends_with("libnccl.so.2") || path.ends_with("libnccl.so.2.25.1") {
                need.nccl = true;
            } else {
                need.runtime = true;
            }
        } else {
            need.worker = true;
        }
    }
    if !m.files.contains_key(&version)
        || absent(&version)?
        || fs::read_to_string(version)? != AUDIO_TAG
    {
        return Ok(WorkerDownloads {
            worker: true,
            runtime: cuda,
            nccl: cuda,
        });
    }
    let tracked = |name: &str| m.files.contains_key(&dest.join(name));
    need.worker |= !tracked("audiocpp_server")
        || !tracked("model_specs/higgs_audio_tts.json")
        || !tracked("model_specs/kokoro_tts.json")
        || (qwen
            && (!tracked("model_specs/qwen3_tts.json") || (!cuda && !tracked("audiocpp_gguf"))));
    Ok(need)
}

fn publish_worker(
    m: &mut Manifest,
    stage: &Path,
    dest: &Path,
    archives: Vec<PathBuf>,
) -> Result<()> {
    let version = dest.join(WORKER_VERSION);
    m.may_replace(&version, Kind::Worker)?;
    publish(m, stage, dest, Kind::Worker)?;
    for archive in archives {
        m.files[&archive].remove(&archive)?;
        m.files.remove(&archive);
    }
    // An interrupted upgrade must not look current on the next setup run.
    let marker = stage.join(WORKER_VERSION);
    fs::write(&marker, AUDIO_TAG)?;
    publish_file(m, &marker, &version, Kind::Worker)
}

fn worker_archive(m: &mut Manifest, key: &str, sum: &str) -> Result<PathBuf> {
    let downloads = m.paths.cache.join("downloads");
    let path = downloads.join(format!("{}-{key}-{sum}.part", m.installation_id));
    // curl -C - must never append a new release to an older archive.
    let stale: Vec<_> = m
        .files
        .iter()
        .filter(|(p, e)| {
            e.kind == Kind::Partial && **p != path && m.worker_archive_key(p) == Some(key)
        })
        .map(|(p, _)| p.clone())
        .collect();
    for old in stale {
        if !absent(&old)? {
            m.files[&old].remove(&old)?;
        }
        m.files.remove(&old);
        m.save()?;
    }
    Ok(path)
}

fn worker(m: &mut Manifest, cuda: bool, family: Family) -> Result<PathBuf> {
    ensure!(
        cfg!(all(target_arch = "x86_64", target_os = "linux")),
        "automatic workers require Linux x86-64, specify --engine for another platform"
    );
    let name = if cuda { "cuda" } else { "vulkan" };
    let dest = m.paths.data.join("engines").join(name);
    let exe = dest.join("audiocpp_server");
    // Upgrade the converter too, even if the user has since switched models.
    let qwen = family == Family::Qwen
        || m.files
            .contains_key(&dest.join("model_specs/qwen3_tts.json"));
    let needed = worker_downloads(m, &dest, cuda, qwen)?;
    if needed == WorkerDownloads::default() {
        eprintln!("Reusing audio.cpp {AUDIO_TAG} {name} worker");
        return Ok(exe);
    }
    m.may_replace(&exe, Kind::Worker)
        .context("use --engine to select an independently installed worker")?;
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
    let audio = format!(
        "https://github.com/0xShug0/audio.cpp/releases/download/{AUDIO_TAG}/audio-{AUDIO_TAG}"
    );
    let mut archives = Vec::new();
    let mut fetch = |key: &str, url: String, sum: &str| -> Result<PathBuf> {
        let file = worker_archive(m, key, sum)?;
        download(m, &file, &url, sum, 0)?;
        archives.push(file.clone());
        Ok(file)
    };
    eprintln!("Preparing audio.cpp {AUDIO_TAG} {name} worker");
    let mut files = vec![
        "./audiocpp_server",
        "./LICENSE",
        "./model_specs/higgs_audio_tts.json",
        "./model_specs/kokoro_tts.json",
    ];
    if qwen {
        files.push("./model_specs/qwen3_tts.json");
    }
    if cuda && needed.worker {
        let worker = fetch(
            "cuda",
            format!("{audio}-bin-ubuntu-x64-cuda12.8-colab.tar.gz"),
            "75d16b23bbfa6deca87ce5c9ca3933cf97831f0bbd7b6ea8738feb8b5e078312",
        )?;
        unpack(&worker, &stage, &files)?;
    }
    let lib = stage.join("lib");
    if needed.runtime || needed.nccl {
        fs::create_dir(&lib)?;
    }
    if needed.runtime {
        let runtime = fetch(
            "cudart",
            format!("{audio}-cudart-ubuntu-x64-cuda12.8.tar.gz"),
            "b46bc4a875e74e773a216946a80b57f81c669a7181ec65975aae1d5671cbef41",
        )?;
        unpack(&runtime, &lib, &[])?;
    }
    if needed.nccl {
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
    }
    if !cuda {
        let worker = fetch(
            "vulkan",
            format!("{audio}-bin-ubuntu-x64-vulkan-portable.tar.gz"),
            "6c01ed5f6a6a6add1d15978ed91f4e229f0f10bbaa7f4a7eb1dd98f7ad8a4564",
        )?;
        if qwen {
            files.push("./audiocpp_gguf");
        }
        files.insert(0, "--wildcards");
        files.push("./libggml*.so*");
        unpack(&worker, &stage, &files)?;
    }
    publish_worker(m, &stage, &dest, archives)?;
    Ok(exe)
}

fn importer(m: &mut Manifest) -> Result<()> {
    let dest = m.paths.data.join("import");
    let managed = m.files.values().any(|e| e.kind == Kind::Import);
    // The standalone setup-import.sh also installs here. Never adopt its files.
    if (!managed || ready(m, &dest, "model.int8.onnx", Kind::Import)?)
        && crate::import::tools_installed(&dest)
    {
        eprintln!("Reusing voice import tools in {}", dest.display());
        return Ok(());
    }
    let data = m.paths.data.clone();
    m.mkdir(&data)?;
    space(&data, 700_000_000)?;
    let stage = tempfile::tempdir_in(&data)?;
    // The script checks the pinned hashes before reusing these inputs.
    // Work on copies so a failed download never changes an installed file.
    for (path, entry) in &m.files {
        if entry.kind == Kind::Import
            && path.parent() == Some(&dest)
            && (path.ends_with("silero-v5.onnx")
                || matches!(
                    path.extension().and_then(|s| s.to_str()),
                    Some("tgz" | "bz2")
                ))
            && !absent(path)?
            && path.symlink_metadata()?.is_file()
        {
            fs::copy(path, stage.path().join(path.file_name().unwrap()))?;
        }
    }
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

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Download {
    Kokoro,
    KokoroMultilingual,
    Higgs,
    QwenBase,
    #[value(name = "qwen-custom-0.6b")]
    CustomSmall,
    #[value(name = "qwen-custom-1.7b")]
    CustomLarge,
}

pub fn download_model(package: Download) -> Result<PathBuf> {
    let (_guard, mut m) =
        manifest::tracked_installation()?.context("managed downloads require kirika setup")?;
    let (family, spec) = match package {
        Download::Kokoro => (Family::Kokoro, *Family::Kokoro.spec()),
        Download::KokoroMultilingual => (Family::Kokoro, model::MULTILINGUAL),
        Download::Higgs => (Family::Higgs, *Family::Higgs.spec()),
        Download::QwenBase => (Family::Qwen, *Family::Qwen.spec()),
        Download::CustomSmall => (
            Family::Qwen,
            model::Model {
                file: model::CUSTOM_SMALL,
                directory: "Qwen3-TTS-12Hz-0.6B-CustomVoice-GGUF",
                size: 1_710_439_392,
                sha256: "7ab6102b0192cc140473334ff69eaabb862b78e3472ee824419092f21859416d",
                description: "Qwen3-TTS 0.6B CustomVoice Q8",
                license: "https://huggingface.co/Qwen/Qwen3-TTS-12Hz-0.6B-CustomVoice",
                ..*Family::Qwen.spec()
            },
        ),
        Download::CustomLarge => (
            Family::Qwen,
            model::Model {
                file: model::CUSTOM_LARGE,
                directory: "Qwen3-TTS-12Hz-1.7B-CustomVoice-GGUF",
                size: 2_817_055_200,
                sha256: "c8ac3f94b6e73f137c0e7ecc9270bc8faec7a476ff799b87e48844d1d0987ac3",
                description: "Qwen3-TTS 1.7B CustomVoice Q8",
                license: "https://huggingface.co/Qwen/Qwen3-TTS-12Hz-1.7B-CustomVoice",
                ..*Family::Qwen.spec()
            },
        ),
    };
    eprintln!(
        "{} • {} MiB • {}",
        spec.description,
        spec.size >> 20,
        spec.license
    );
    weights(&mut m, None, family, &spec)
}

pub fn ensure_worker_family(cfg: &Config, family: Family) -> Result<()> {
    if family != Family::Qwen {
        return Ok(());
    }
    if let Some((_guard, mut m)) = manifest::tracked_installation()? {
        for (name, cuda) in [("cuda", true), ("vulkan", false)] {
            let exe = m
                .paths
                .data
                .join("engines")
                .join(name)
                .join("audiocpp_server");
            if m.files.contains_key(&exe)
                && [&cfg.engine, &cfg.cuda_engine, &cfg.vulkan_engine]
                    .into_iter()
                    .flatten()
                    .any(|path| path == &exe)
            {
                worker(&mut m, cuda, family)?;
            }
        }
    }
    Ok(())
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
        let (repository, suffix) = match spec.file {
            model::CUSTOM_SMALL => (
                "https://huggingface.co/estebanstifli/audio.cpp-gguf/resolve/ebba44113306dc996012876fda7ea0f0bd21b8f0",
                "-custom-small",
            ),
            model::CUSTOM_LARGE => (
                "https://huggingface.co/audio-cpp/audio.cpp-gguf/resolve/b0cc520b36ebcf0434a97184224a670677379895",
                "-custom-large",
            ),
            _ => (
                WEIGHTS,
                if spec.file == MULTILINGUAL_FILE {
                    "-multilingual"
                } else if family == Family::Kokoro {
                    "-kokoro"
                } else if family == Family::Qwen {
                    "-qwen"
                } else {
                    ""
                },
            ),
        };
        let part = dir.join(format!(".kirika-{}{suffix}.part", m.installation_id));
        download(
            m,
            &part,
            &format!("{repository}/{}/{}", spec.directory, spec.file),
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

pub fn saved(config_dir: &Path) -> Result<Option<Config>> {
    let file = config_dir.join("config.toml");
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
                let needs_qwen = cfg.models.iter().any(|r| r.family == Family::Qwen);
                match worker(
                    m,
                    cuda,
                    if needs_qwen {
                        Family::Qwen
                    } else {
                        cfg.model_family
                    },
                ) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_worker_upgrade_refreshes_files_and_records_the_release_last() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let paths = Paths::at(Some(tmp.path().join("home")))?;
        let mut m = Manifest::fresh(paths.clone())?;
        m.mkdir(&paths.state)?;
        let dest = paths.data.join("engines/vulkan");
        let stage = tmp.path().join("stage");
        m.mkdir(&dest.join("model_specs"))?;
        fs::create_dir_all(stage.join("model_specs"))?;
        let files = [
            "audiocpp_server",
            "audiocpp_gguf",
            "model_specs/kokoro_tts.json",
            "model_specs/higgs_audio_tts.json",
            "model_specs/qwen3_tts.json",
            "libggml.so",
        ];
        for file in files {
            fs::write(dest.join(file), "old")?;
            m.record(&dest.join(file), Kind::Worker)?;
            fs::write(stage.join(file), "new")?;
        }
        assert!(worker_downloads(&m, &dest, false, true)?.worker);
        publish_worker(&mut m, &stage, &dest, vec![])?;
        let mut m = Manifest::load(&paths)?;
        assert_eq!(
            worker_downloads(&m, &dest, false, true)?,
            WorkerDownloads::default()
        );
        for file in files {
            assert_eq!(fs::read_to_string(dest.join(file))?, "new");
        }

        fs::write(dest.join(WORKER_VERSION), "older")?;
        m.record(&dest.join(WORKER_VERSION), Kind::Worker)?;
        assert!(worker_downloads(&m, &dest, false, true)?.worker);
        fs::write(dest.join("LICENSE"), "user file")?;
        fs::write(stage.join("LICENSE"), "new")?;
        assert!(publish_worker(&mut m, &stage, &dest, vec![]).is_err());
        assert_eq!(fs::read_to_string(dest.join("LICENSE"))?, "user file");
        assert!(worker_downloads(&m, &dest, false, true)?.worker);
        fs::write(dest.join("audiocpp_server"), "edited")?;
        assert!(worker_downloads(&m, &dest, false, true).is_err());
        Ok(())
    }

    #[test]
    fn a_current_cuda_install_reuses_each_intact_archive() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let paths = Paths::at(Some(tmp.path().join("home")))?;
        let mut m = Manifest::fresh(paths.clone())?;
        let dest = paths.data.join("engines/cuda");
        m.mkdir(&dest.join("model_specs"))?;
        m.mkdir(&dest.join("lib"))?;
        for file in [
            WORKER_VERSION,
            "audiocpp_server",
            "model_specs/higgs_audio_tts.json",
            "model_specs/kokoro_tts.json",
            "lib/libcudart.so",
            "lib/libnccl.so.2",
        ] {
            fs::write(dest.join(file), AUDIO_TAG)?;
            m.record(&dest.join(file), Kind::Worker)?;
        }
        assert_eq!(
            worker_downloads(&m, &dest, true, false)?,
            WorkerDownloads::default()
        );
        assert_eq!(
            worker_downloads(&m, &dest, true, true)?,
            WorkerDownloads {
                worker: true,
                ..Default::default()
            }
        );
        fs::remove_file(dest.join("lib/libnccl.so.2"))?;
        assert_eq!(
            worker_downloads(&m, &dest, true, false)?,
            WorkerDownloads {
                nccl: true,
                ..Default::default()
            }
        );
        Ok(())
    }

    #[test]
    fn worker_download_resumes_only_the_same_archive() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let paths = Paths::at(Some(tmp.path().join("home")))?;
        let mut m = Manifest::fresh(paths.clone())?;
        m.mkdir(&paths.state)?;
        let downloads = paths.cache.join("downloads");
        m.mkdir(&downloads)?;
        let legacy = downloads.join(format!("{}-cuda.part", m.installation_id));
        fs::write(&legacy, "legacy")?;
        m.record(&legacy, Kind::Partial)?;
        let sum = "a".repeat(64);
        let current = worker_archive(&mut m, "cuda", &sum)?;
        assert!(!legacy.exists() && !current.exists());
        fs::write(&current, "partial")?;
        m.record(&current, Kind::Partial)?;
        m.save()?;
        let mut m = Manifest::load(&paths)?;
        assert_eq!(worker_archive(&mut m, "cuda", &sum)?, current);
        assert_eq!(fs::read_to_string(&current)?, "partial");
        let next = worker_archive(&mut m, "cuda", &"b".repeat(64))?;
        assert!(!current.exists() && !next.exists());
        Ok(())
    }
}
