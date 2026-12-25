//! Receipts are scoped to a resolved layout. Never turn an arbitrary path in a
//! configuration file into a deletion request.
use super::*;
use rustix::fs::{AtFlags, CWD, Mode, OFlags, ResolveFlags, openat2, unlinkat};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::ErrorKind,
    os::unix::fs::MetadataExt,
};

const MANIFEST_SIZE_LIMIT: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Binary,
    Marker,
    Partial,
    Worker,
    Import,
    Model,
    Cache,
    Lock,
    Personal,
    Voice,
    Log,
    Shortcut,
    Completion,
    Skill,
    Service,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub struct Entry {
    pub kind: Kind,
    pub digest: String,
    dev: u64,
    ino: u64,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema_version: u32,
    pub installation_id: String,
    pub version: String,
    pub paths: Paths,
    pub models_dir: PathBuf,
    pub model: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_family: Option<crate::model::Family>,
    pub client: bool,
    pub headless: bool,
    // Omit the default to preserve the checksum of existing v1 receipts.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub manual_start: bool,
    pub portable: bool,
    pub with_import: bool,
    pub files: BTreeMap<PathBuf, Entry>,
    pub directories: BTreeSet<PathBuf>,
    pub integrations: BTreeSet<String>,
    checksum: String,
}

pub fn digest(mut reader: impl io::Read) -> Result<String> {
    let mut h = Sha256::new();
    io::copy(&mut reader, &mut h)?;
    Ok(format!("{:x}", h.finalize()))
}

pub fn hash(path: &Path) -> Result<String> {
    let f = File::from(openat2(
        CWD,
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )?);
    ensure!(
        f.metadata()?.is_file(),
        "expected regular file at {}",
        path.display()
    );
    digest(f)
}

pub(super) fn directory(path: &Path) -> io::Result<File> {
    Ok(File::from(openat2(
        CWD,
        path,
        OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::RDONLY,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )?))
}

pub fn absent(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e.into()),
    }
}

// Pin the parent before inspecting the leaf. Never follow an intermediate
// symlink, including when removing an installer-created shortcut.
fn pinned(path: &Path) -> Result<File> {
    directory(path.parent().context("missing parent")?)
        .with_context(|| format!("unsafe or inaccessible parent of {}", path.display()))
}

impl Entry {
    #[cfg(feature = "server")]
    pub fn same_file(&self, meta: &fs::Metadata) -> bool {
        self.dev == meta.dev() && self.ino == meta.ino()
    }
    pub fn read(path: &Path, kind: Kind) -> Result<Self> {
        let parent = pinned(path)?;
        Self::at(&parent, path, kind)
    }

    fn at(parent: &File, path: &Path, kind: Kind) -> Result<Self> {
        let name = path.file_name().context("missing filename")?;
        let stat = rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
        let digest = if rustix::fs::FileType::from_raw_mode(stat.st_mode).is_symlink() {
            ensure!(
                matches!(kind, Kind::Worker | Kind::Import | Kind::Shortcut),
                "unexpected symlink"
            );
            let target = rustix::fs::readlinkat(parent, name, Vec::new())?;
            format!("link:{}", target.to_str()?)
        } else {
            ensure!(
                rustix::fs::FileType::from_raw_mode(stat.st_mode).is_file() && stat.st_nlink == 1,
                "not a private regular file"
            );
            let f = File::from(rustix::fs::openat(
                parent,
                name,
                OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
                Mode::empty(),
            )?);
            ensure!(
                f.metadata()?.ino() == stat.st_ino,
                "file changed during verification"
            );
            digest(f)?
        };
        Ok(Self {
            kind,
            digest,
            dev: stat.st_dev,
            ino: stat.st_ino,
        })
    }

    pub fn check(&self, path: &Path) -> Result<()> {
        ensure!(
            &Self::read(path, self.kind)? == self,
            "changed file {}",
            path.display()
        );
        Ok(())
    }

    // Editors may replace train.jsonl atomically. Accept the current regular
    // file for repair and migration only. Purge still checks the import receipt.
    pub fn maintenance_snapshot(&self, path: &Path) -> Result<Self> {
        let current = Self::read(path, self.kind)?;
        ensure!(
            current == *self || (self.kind == Kind::Voice && path.ends_with("dataset/train.jsonl")),
            "changed file {}",
            path.display()
        );
        Ok(current)
    }

    pub fn remove(&self, path: &Path) -> Result<()> {
        let parent = pinned(path)?;
        ensure!(
            &Self::at(&parent, path, self.kind)? == self,
            "changed file {}",
            path.display()
        );
        unlinkat(&parent, path.file_name().unwrap(), AtFlags::empty())?;
        Ok(())
    }
}

pub fn unit() -> Result<PathBuf> {
    Ok(paths::standard("XDG_CONFIG_HOME", ".config")?.join("systemd/user/kirika.service"))
}

fn voice_file(relative: &Path) -> bool {
    if matches!(
        relative.file_name().and_then(|n| n.to_str()),
        Some("reference.wav" | "reference.txt" | "metadata.json" | "voice.toml")
    ) {
        return true;
    }
    let mut parts = relative.iter();
    let Some(name) = parts.next().and_then(|v| v.to_str()) else {
        return false;
    };
    if crate::speech::voice_name(name).is_err() {
        return false;
    }
    dataset_or_training_file(parts.as_path())
}

pub(super) fn dataset_or_training_file(path: &Path) -> bool {
    let file = path.to_str().unwrap_or_default();
    if let Some(clip) = file.strip_prefix("dataset/") {
        return clip == "train.jsonl" || crate::model::dataset_clip(clip);
    }
    let Some(file) = file
        .strip_prefix("trained/qwen3-tts-0.6b/")
        .or_else(|| file.strip_prefix("trained/qwen3-tts-0.6b-full/"))
    else {
        return false;
    };
    matches!(
        file,
        "manifest.json" | "model-q8_0.gguf" | "model-q4_k.gguf" | "model-f16.gguf"
    ) || file
        .strip_prefix("checkpoint/")
        .is_some_and(|f| crate::model::CHECKPOINT_FILES.contains(&f))
}

impl Manifest {
    pub fn checksum_matches(&self, other: &Self) -> bool {
        self.checksum == other.checksum
    }
    pub fn fresh(paths: Paths) -> Result<Self> {
        let mut id = [0u8; 16];
        getrandom::fill(&mut id)?;
        Ok(Self {
            schema_version: 1,
            installation_id: format!("{:032x}", u128::from_le_bytes(id)),
            version: env!("CARGO_PKG_VERSION").into(),
            models_dir: paths.data.join("models"),
            paths,
            model: None,
            model_family: None,
            client: false,
            headless: false,
            manual_start: false,
            portable: false,
            with_import: false,
            files: BTreeMap::new(),
            directories: BTreeSet::new(),
            integrations: BTreeSet::new(),
            checksum: String::new(),
        })
    }

    pub fn load(paths: &Paths) -> Result<Self> {
        let path = paths.manifest();
        let file = File::from(
            openat2(
                CWD,
                &path,
                OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
                Mode::empty(),
                ResolveFlags::NO_SYMLINKS,
            )
            .with_context(|| format!("cannot open installation record at {}", path.display()))?,
        );
        let meta = file.metadata()?;
        ensure!(
            meta.is_file()
                && meta.mode() & 0o077 == 0
                && meta.uid() == rustix::process::geteuid().as_raw()
                && meta.len() < MANIFEST_SIZE_LIMIT,
            "unsafe installation record"
        );
        let mut m: Self = serde_json::from_reader(file).context("invalid installation record")?;
        let checksum = std::mem::take(&mut m.checksum);
        ensure!(
            m.schema_version == 1
                && &m.paths == paths
                && checksum == digest(&serde_json::to_vec(&m)?[..])?,
            "damaged installation record or different storage layout, refusing changes"
        );
        m.checksum = checksum;
        ensure!(
            m.integrations
                .iter()
                .all(|name| matches!(name.as_str(), "codex" | "claude"))
                && (!m.portable || m.integrations.is_empty())
                && m.installation_id.len() == 32
                && m.installation_id.bytes().all(|b| b.is_ascii_hexdigit())
                && paths::absolute(&m.models_dir)? == m.models_dir,
            "invalid installation metadata"
        );
        for (path, entry) in &m.files {
            ensure!(
                m.allowed(path, entry.kind)?,
                "invalid managed path {}",
                path.display()
            );
        }
        Ok(m)
    }

    pub fn lock(paths: &Paths) -> Result<File> {
        let dir = directory(&paths.state)?;
        let meta = dir.metadata()?;
        ensure!(
            meta.uid() == rustix::process::geteuid().as_raw() && meta.mode() & 0o022 == 0,
            "state directory must be user-owned and not writable by others"
        );
        dir.try_lock()
            .context("another installation operation is in progress")?;
        Ok(dir)
    }

    // Legacy partials have no archive digest. Recognize them for cleanup, but
    // only resume a transfer whose name includes the expected SHA-256.
    pub fn worker_archive_key<'a>(&self, path: &'a Path) -> Option<&'a str> {
        if path.parent()? != self.paths.cache.join("downloads") {
            return None;
        }
        let suffix = path
            .file_name()?
            .to_str()?
            .strip_prefix(&self.installation_id)?
            .strip_prefix('-')?
            .strip_suffix(".part")?;
        let key = match suffix.split_once('-') {
            Some((key, sha)) if sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit()) => {
                key
            }
            _ => suffix,
        };
        matches!(key, "cuda" | "cudart" | "vulkan" | "nccl").then_some(key)
    }

    fn allowed(&self, path: &Path, kind: Kind) -> Result<bool> {
        if paths::absolute(path)? != path {
            return Ok(false);
        }
        let p = &self.paths;
        Ok(match kind {
            Kind::Partial => {
                path == self
                    .models_dir
                    .join(format!(".kirika-{}.part", self.installation_id))
                    || path
                        == self
                            .models_dir
                            .join(format!(".kirika-{}-kokoro.part", self.installation_id))
                    || path
                        == self.models_dir.join(format!(
                            ".kirika-{}-multilingual.part",
                            self.installation_id
                        ))
                    || path
                        == self
                            .models_dir
                            .join(format!(".kirika-{}-qwen.part", self.installation_id))
                    || ["custom-small", "custom-large"].iter().any(|tag| {
                        path == self
                            .models_dir
                            .join(format!(".kirika-{}-{tag}.part", self.installation_id))
                    })
                    || self.worker_archive_key(path).is_some()
                    || path
                        == p.cache
                            .join("downloads")
                            .join(format!("{}-mecab.part", self.installation_id))
            }
            Kind::Binary => path == p.executable,
            Kind::Marker => p.home.is_some() && path == p.data.join("bin/.kirika-home"),
            Kind::Shortcut => !self.portable && p.home.is_some() && path == paths::shortcut()?,
            Kind::Completion => {
                !self.portable && completions::paths(self)?.iter().any(|(_, p)| p == path)
            }
            Kind::Skill => {
                !self.portable && integrations::skill_paths()?.iter().any(|(_, p)| p == path)
            }
            Kind::Service => !self.portable && path == unit()?,
            Kind::Worker => path.starts_with(p.data.join("engines")),
            Kind::Import => path.starts_with(p.data.join("import")),
            Kind::Model => [
                HIGGS_FILE,
                KOKORO_FILE,
                MULTILINGUAL_FILE,
                QWEN_FILE,
                crate::model::CUSTOM_SMALL,
                crate::model::CUSTOM_LARGE,
            ]
            .iter()
            .any(|file| path == self.models_dir.join(file)),
            Kind::Cache => {
                path.starts_with(p.cache.join("errors"))
                    && path.extension().is_some_and(|v| v == "wav")
            }
            Kind::Log => ["errors.log", "errors.log.1"]
                .iter()
                .any(|v| path == p.logs.join(v)),
            Kind::Lock => path == p.config.join("worker.lock"),
            Kind::Personal => ["token", crate::client::SETTINGS_FILE, "config.toml"]
                .iter()
                .any(|v| path == p.config.join(v)),
            Kind::Voice => path
                .strip_prefix(p.data.join("voices"))
                .is_ok_and(voice_file),
        })
    }

    pub(super) fn stage(&mut self) -> Result<tempfile::NamedTempFile> {
        self.checksum.clear();
        self.checksum = digest(&serde_json::to_vec(&self)?[..])?;
        let contents = serde_json::to_vec_pretty(&self)?;
        ensure!(
            (contents.len() as u64) < MANIFEST_SIZE_LIMIT,
            "installation record must be smaller than 16 MiB"
        );
        let mut f = tempfile::NamedTempFile::new_in(&self.paths.state)?;
        f.write_all(&contents)?;
        f.as_file().sync_all()?;
        Ok(f)
    }

    pub fn save(&mut self) -> Result<()> {
        self.stage()?.persist(self.paths.manifest())?;
        Ok(())
    }

    pub fn mkdir(&mut self, dir: &Path) -> Result<()> {
        let mut missing = Vec::new();
        for p in dir.ancestors() {
            if !absent(p)? {
                directory(p).with_context(|| {
                    format!("expected directory without symlinks at {}", p.display())
                })?;
                break;
            }
            missing.push(p);
        }
        for p in missing.into_iter().rev() {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(p)?;
            if self.within(p) {
                self.directories.insert(p.into());
            }
        }
        Ok(())
    }

    fn within(&self, path: &Path) -> bool {
        let p = &self.paths;
        [
            &p.state,
            &p.cache,
            &p.config,
            &p.logs,
            &p.data,
            &self.models_dir,
        ]
        .iter()
        .any(|root| path.starts_with(root))
    }

    pub fn marker(&mut self) -> Result<()> {
        if self.paths.home.is_none() {
            return Ok(());
        }
        let marker = self.paths.data.join("bin/.kirika-home");
        if !absent(&marker)? {
            return self.may_replace(&marker, Kind::Marker);
        }
        let mut file = File::create_new(&marker)?;
        writeln!(file, "{}", self.installation_id)?;
        self.record(&marker, Kind::Marker)
    }

    pub fn shared_model(&self) -> bool {
        self.models_dir != self.paths.data.join("models")
            && !self.directories.contains(&self.models_dir)
    }

    pub fn record(&mut self, path: &Path, kind: Kind) -> Result<()> {
        self.record_from(path, path, kind)
    }

    fn record_from(&mut self, source: &Path, path: &Path, kind: Kind) -> Result<()> {
        ensure!(
            self.allowed(path, kind)?,
            "unmanaged location {}",
            path.display()
        );
        self.files.insert(path.into(), Entry::read(source, kind)?);
        Ok(())
    }

    fn voice_tree(&mut self, source: &Path, dest: &Path) -> Result<()> {
        self.directories.insert(dest.into());
        for child in fs::read_dir(source)? {
            let child = child?;
            let path = dest.join(child.file_name());
            if child.file_type()?.is_dir() {
                self.voice_tree(&child.path(), &path)?;
            } else {
                self.record_from(&child.path(), &path, Kind::Voice)?;
            }
        }
        Ok(())
    }

    pub fn may_replace(&self, path: &Path, kind: Kind) -> Result<()> {
        if !absent(path)? {
            let entry = self
                .files
                .get(path)
                .filter(|e| e.kind == kind)
                .with_context(|| format!("refusing to replace untracked {}", path.display()))?;
            entry.check(path)?;
        }
        Ok(())
    }

    // Optional agent and shell files may already belong to the user.
    pub fn install_generated(
        &mut self,
        path: &Path,
        kind: Kind,
        generate: impl FnOnce() -> Result<Vec<u8>>,
    ) -> Result<()> {
        let missing = absent(path)?;
        if !missing {
            let Some(entry) = self.files.get(path).filter(|e| e.kind == kind) else {
                eprintln!("Keeping existing {}", path.display());
                return Ok(());
            };
            if entry.check(path).is_err() {
                eprintln!("Keeping modified {}", path.display());
                return Ok(());
            }
        }
        let contents = generate()?;
        if !missing && self.files[path].digest == digest(&contents[..])? {
            return Ok(());
        }
        let parent = path.parent().unwrap();
        self.mkdir(parent)?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        tmp.write_all(&contents)?;
        if missing {
            tmp.persist_noclobber(path)?;
        } else {
            tmp.persist(path)?;
        }
        self.record(path, kind)?;
        self.save()
    }

    pub fn cleanup(&mut self) -> Result<()> {
        if !self.files.is_empty() || !self.integrations.is_empty() {
            return self.save();
        }
        let path = self.paths.manifest();
        unlinkat(pinned(&path)?, "installation.json", AtFlags::empty())?;
        for dir in self.directories.iter().rev() {
            if self.within(dir)
                && paths::absolute(dir).as_ref().is_ok_and(|p| p == dir)
                && let (Ok(fd), Some(name)) = (pinned(dir), dir.file_name())
            {
                // Only rmdir. A directory containing any other data always survives.
                let _ = unlinkat(fd, name, AtFlags::REMOVEDIR);
            }
        }
        Ok(())
    }
}

pub(super) fn tracked_installation() -> Result<Option<(File, Manifest)>> {
    // A standalone client only needs a config directory.
    let Ok(state) = paths::xdg("XDG_STATE_HOME", ".local/state") else {
        return Ok(None);
    };
    if absent(&state.join("installation.json"))? {
        return Ok(None);
    }
    let paths = Paths::current()?;
    let guard = Manifest::lock(&paths)?;
    Ok(Some((guard, Manifest::load(&paths)?)))
}

#[cfg(feature = "server")]
pub fn install_import(source: &Path, dest: &Path) -> Result<()> {
    let mut tracked = tracked_installation()?;
    publish_import(source, dest, tracked.as_mut().map(|(_, m)| m))
}

#[cfg(any(feature = "server", test))]
pub(super) fn publish_import(
    source: &Path,
    dest: &Path,
    manifest: Option<&mut Manifest>,
) -> Result<()> {
    use rustix::fs::{RenameFlags, renameat_with};
    // A same-directory rename preserves the staged files' identities. Check the
    // complete receipt before making a potentially large dataset visible.
    let pending = if let Some(m) = manifest {
        m.voice_tree(source, dest)?;
        Some((m.stage()?, m.paths.manifest()))
    } else {
        None
    };
    renameat_with(CWD, source, CWD, dest, RenameFlags::NOREPLACE).context("install voice")?;
    if let Some((file, path)) = pending {
        file.persist(path)
            .context("voice installed but could not save installation record")?;
    }
    Ok(())
}

// Reset is explicit and also works for malformed or already missing settings.
// Serialize the deletion with maintenance and allow a retry after a failed save.
pub fn reset_client_settings(path: &Path) -> Result<()> {
    let tracked = tracked_installation()?;
    match fs::remove_file(path) {
        Ok(()) => eprintln!("Removed {}", path.display()),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("remove {}", path.display())),
    }
    if let Some((_guard, mut m)) = tracked
        && m.files.remove(path).is_some()
    {
        m.cleanup()?;
    }
    Ok(())
}

// Called only after a successful write by Kirika. Never adopt pre-existing
// user files just because they were present in a directory during setup.
pub fn written(path: &Path, kind: Kind, new: bool) {
    let track = || -> Result<()> {
        let Some((_lock, mut m)) = tracked_installation()? else {
            return Ok(());
        };
        if !new && !m.files.contains_key(path) {
            return Ok(());
        }
        if kind == Kind::Voice && path.symlink_metadata()?.is_dir() {
            m.voice_tree(path, path)?
        } else {
            m.record(path, kind)?
        }
        m.save()
    };
    if let Err(e) = track() {
        eprintln!(
            "Warning: could not update installation record for {}: {e:#}",
            path.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_receipt_keeps_the_previous_installation_readable() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let paths = Paths::at(Some(tmp.path().join("app")))?;
        let mut m = Manifest::fresh(paths.clone())?;
        m.mkdir(&paths.state)?;
        m.save()?;
        let previous = fs::read(paths.manifest())?;
        // Reach the exact on-disk limit without creating thousands of WAVs.
        m.version
            .push_str(&"x".repeat(MANIFEST_SIZE_LIMIT as usize - previous.len()));
        assert!(m.save().is_err());
        // From just below the limit, even a single clip would overflow.
        m.version.pop();
        let root = paths.data.join("voices");
        fs::create_dir(&root)?;
        let staging = tempfile::tempdir_in(&root)?;
        let dataset = staging.path().join("dataset");
        fs::create_dir(&dataset)?;
        fs::write(dataset.join("0001.wav"), b"recording")?;
        let dest = root.join("demo");
        let error = publish_import(staging.path(), &dest, Some(&mut m)).unwrap_err();
        assert!(error.to_string().contains("16 MiB"));
        assert!(!dest.exists());
        assert!(dataset.join("0001.wav").exists());
        assert_eq!(fs::read(paths.manifest())?, previous);
        Manifest::load(&paths)?;
        Ok(())
    }

    #[test]
    fn maintenance_accepts_transcript_edits_but_rejects_replaced_clips_and_links() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("dataset");
        fs::create_dir(&dir)?;
        let rows = dir.join("train.jsonl");
        let clip = dir.join("0001.wav");
        fs::write(&rows, "original")?;
        fs::write(&clip, "recording")?;
        let original = Entry::read(&rows, Kind::Voice)?;
        let recording = Entry::read(&clip, Kind::Voice)?;
        fs::write(&rows, "corrected")?;
        let snapshot = original.maintenance_snapshot(&rows)?;
        assert!(original.check(&rows).is_err());
        fs::write(&rows, "edited again")?;
        assert!(snapshot.check(&rows).is_err());
        assert!(snapshot.remove(&rows).is_err());
        assert_eq!(fs::read_to_string(&rows)?, "edited again");
        fs::write(&clip, "changed")?;
        assert!(recording.maintenance_snapshot(&clip).is_err());
        fs::rename(&rows, dir.join("backup"))?;
        std::os::unix::fs::symlink(&clip, &rows)?;
        assert!(original.maintenance_snapshot(&rows).is_err());
        Ok(())
    }
}
