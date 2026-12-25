//! Explicit deletion also works for incomplete voices and edited transcripts.
use super::{Kind, Manifest, confirm, desktop, manifest, variable};
use crate::{Family, cli::DeleteVoice, training::Method, voices, xdg};
use anyhow::{Context, Result, ensure};
use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, ResolveFlags, openat2, statat, unlinkat};
use std::{
    fs::File,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    rc::Rc,
};

fn check_config(target: &Path, record: Option<&Manifest>) -> Result<()> {
    let inside = |path: &Path| {
        path.starts_with(target) || path.canonicalize().is_ok_and(|p| p.starts_with(target))
    };
    let saved = desktop::saved(&xdg("XDG_CONFIG_HOME", ".config")?)
        .context("cannot check the configured voice")?;
    if let Some(cfg) = &saved {
        for model in &cfg.models {
            ensure!(
                !inside(&model.path),
                "configured model {} is inside the deletion target. Run kirika models remove {} first",
                model.path.display(),
                model.id
            );
            if let Some(name) = &model.voice
                && model.family != Family::Kokoro
            {
                ensure!(
                    !inside(&voices::installed(name)?),
                    "reference is used by registered model {}",
                    model.id
                );
            }
        }
        if cfg.default_voice.is_some() || cfg.models.iter().any(|m| !m.aliases.is_empty()) {
            let catalog = crate::registry::Registry::load(cfg)?;
            let uses_target = |name: &str| -> Result<bool> {
                let (entry, native) = catalog.lookup(name)?;
                Ok(entry
                    .library
                    .presets
                    .get(native)
                    .is_some_and(|r| inside(&r.voice_ref)))
            };
            let default = &catalog.list.default_voice;
            ensure!(
                !uses_target(default)?,
                "select another default voice with kirika voices default NAME before deleting {default}"
            );
            // A missing alias source would invalidate the entire catalog.
            for model in &cfg.models {
                for alias in model.aliases.values() {
                    ensure!(
                        !uses_target(alias)?,
                        "reference is used by alias {alias}. Run kirika models remove {} first",
                        model.id
                    );
                }
            }
        } else {
            ensure!(
                cfg.model_family == Family::Kokoro
                    || cfg.qwen_speaker.is_some()
                    || !inside(&cfg.voice_dir),
                "this is the default voice. Select another with kirika voices default NAME first"
            );
        }
    }
    let model = saved.as_ref().map(|cfg| &cfg.model);
    let override_model = variable("KIRIKA_MODEL")
        .or_else(|| Some(variable("KIRIKA_MODELS_DIR")?.join(model?.file_name()?)));
    for path in [
        model,
        override_model.as_ref(),
        record.and_then(|m| m.model.as_ref()),
    ]
    .into_iter()
    .flatten()
    {
        ensure!(
            !inside(path),
            "configured model {} is inside the deletion target. Switch models before deleting it",
            path.display()
        );
    }
    Ok(())
}

fn known_directory(relative: &Path) -> bool {
    if matches!(relative.to_str(), Some("emotions" | "dataset" | "trained")) {
        return true;
    }
    if let Ok(label) = relative.strip_prefix("emotions") {
        return label
            .to_str()
            .is_some_and(|s| voices::EMOTIONS.contains(&s));
    }
    [Method::Embedding, Method::Full].into_iter().any(|method| {
        relative
            .strip_prefix("trained")
            .and_then(|p| p.strip_prefix(method.directory()))
            .is_ok_and(|p| {
                matches!(
                    p.to_str(),
                    Some("" | "checkpoint" | "checkpoint/speech_tokenizer")
                )
            })
    })
}

fn known_file(relative: &Path) -> bool {
    let parent = relative.parent().unwrap_or(Path::new(""));
    if parent == Path::new("") && relative == Path::new("metadata.json") {
        return true;
    }
    if parent == Path::new("") || parent.parent() == Some(Path::new("emotions")) {
        return matches!(
            relative.file_name().and_then(|f| f.to_str()),
            Some("reference.wav" | "reference.txt" | "voice.toml")
        );
    }
    manifest::dataset_or_training_file(relative)
}

// Keep a handle for each directory, even across the confirmation prompt. Only
// unlink the inspected names. A recursive path removal could follow a swapped
// ancestor or delete unrelated files added after the preview.
struct Item {
    parent: Rc<File>,
    path: PathBuf,
    inode: u64,
    flags: AtFlags,
}

impl Item {
    fn check(&self) -> Result<()> {
        let name = self.path.file_name().context("missing filename")?;
        let current = statat(&*self.parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
        ensure!(
            current.st_ino == self.inode,
            "entry changed during deletion: {}",
            self.path.display()
        );
        Ok(())
    }

    fn remove(&self) -> Result<()> {
        self.check()?;
        let name = self.path.file_name().context("missing filename")?;
        unlinkat(&*self.parent, name, self.flags)
            .with_context(|| format!("remove {}", self.path.display()))?;
        Ok(())
    }
}

fn open_dir(parent: &File, path: &Path) -> Result<File> {
    Ok(openat2(
        parent,
        path,
        OFlags::DIRECTORY | OFlags::RDONLY | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV,
    )
    .with_context(|| format!("expected a regular directory at {}", path.display()))?
    .into())
}

fn collect(parent: Rc<File>, path: &Path, voice: &Path, plan: &mut Vec<Item>) -> Result<()> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("invalid directory name")?;
    let dir = Rc::new(open_dir(&parent, Path::new(name))?);
    for entry in Dir::read_from(&*dir)? {
        let entry = entry?;
        let file = entry.file_name().to_str()?;
        if matches!(file, "." | "..") {
            continue;
        }
        let child = path.join(file);
        let relative = child.strip_prefix(voice)?;
        let stat = statat(&*dir, file, AtFlags::SYMLINK_NOFOLLOW)?;
        let kind = FileType::from_raw_mode(stat.st_mode);
        if kind.is_dir() && known_directory(relative) {
            collect(dir.clone(), &child, voice, plan)?;
        } else {
            ensure!(
                kind.is_file() && stat.st_nlink == 1 && known_file(relative),
                "refusing to delete an unexpected or linked entry: {}",
                child.display()
            );
            plan.push(Item {
                parent: dir.clone(),
                path: child,
                inode: stat.st_ino,
                flags: AtFlags::empty(),
            });
        }
    }
    plan.push(Item {
        parent,
        path: path.into(),
        inode: dir.metadata()?.ino(),
        flags: AtFlags::REMOVEDIR,
    });
    Ok(())
}

pub(crate) fn delete_voice(opts: DeleteVoice) -> Result<()> {
    let mut tracked = manifest::tracked_installation()?;
    let record = tracked.as_mut().map(|(_, m)| m);
    let voice = voices::installed(&opts.name)?;
    let mut target = voice.clone();
    if opts.trained_only {
        target.push("trained");
        if let Some(method) = opts.method {
            target.push(method.directory());
        }
    }
    let root = voice.parent().context("missing voice library")?;
    let library = manifest::directory(root).context("cannot safely open the voice library")?;
    let parent = target
        .parent()
        .context("missing voice parent")?
        .strip_prefix(root)?;
    let parent = if parent.as_os_str().is_empty() {
        library
    } else {
        open_dir(&library, parent)?
    };
    let mut plan = Vec::new();
    collect(Rc::new(parent), &target, &voice, &mut plan)
        .with_context(|| format!("cannot delete {}", target.display()))?;
    check_config(&target, record.as_deref())?;
    let count = plan.iter().filter(|i| i.flags.is_empty()).count();
    println!(
        "{} ({count} files)  {}",
        if opts.trained_only {
            "Training results"
        } else {
            "Entire voice"
        },
        target.display()
    );
    if opts.dry_run {
        for item in &plan {
            println!("Would remove  {}", item.path.display());
        }
        return Ok(());
    }
    ensure!(
        opts.yes || confirm("Permanently delete these files?")?,
        "cancelled"
    );
    if !opts.yes {
        // Check for replacements made while the prompt was open, before
        // removing any files from the pinned directories.
        for item in plan.iter().rev() {
            item.check()?;
        }
        check_config(&target, record.as_deref())?;
    }
    remove(&plan, record)?;
    println!("Deleted {}", target.display());
    Ok(())
}

fn remove(plan: &[Item], record: Option<&mut Manifest>) -> Result<()> {
    let (outer, contents) = plan.split_last().context("empty deletion plan")?;
    let target = &outer.path;
    let pending = if let Some(m) = record {
        m.files
            .retain(|p, e| e.kind != Kind::Voice || !p.starts_with(target));
        m.directories.retain(|p| !p.starts_with(target));
        Some((m.stage()?, m.paths.manifest()))
    } else {
        None
    };
    // Leave the outer directory in place until the receipt is saved, so a
    // failed removal or save can be retried under the same name.
    for item in contents {
        item.remove()?;
    }
    if let Some((file, path)) = pending {
        file.persist(path)
            .context("could not save installation record, retry deletion")?;
    }
    outer.remove()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Paths;
    use std::fs;

    #[test]
    fn receipt_forgets_only_the_deleted_tree_and_accepts_a_new_import() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let paths = Paths::at(Some(tmp.path().join("app")))?;
        let mut m = Manifest::fresh(paths.clone())?;
        let library = paths.data.join("voices");
        m.mkdir(&paths.state)?;
        m.mkdir(&library)?;
        let voice = library.join("demo");
        let trained = voice.join("trained");
        let install = |dir: &Path, record: &mut Manifest| -> Result<()> {
            let stage = tempfile::tempdir_in(&library)?;
            fs::write(stage.path().join("reference.txt"), "test")?;
            let output = stage.path().join("trained/qwen3-tts-0.6b");
            fs::create_dir_all(&output)?;
            fs::write(output.join("manifest.json"), "{}")?;
            manifest::publish_import(stage.path(), dir, Some(record))
        };
        install(&voice, &mut m)?;
        let other = library.join("demo2");
        install(&other, &mut m)?;
        for target in [&trained, &voice] {
            let parent = manifest::directory(target.parent().unwrap())?;
            let mut plan = Vec::new();
            collect(Rc::new(parent), target, &voice, &mut plan)?;
            remove(&plan, Some(&mut m))?;
            m = Manifest::load(&paths)?;
            assert!(!m.files.keys().any(|p| p.starts_with(target)));
            assert!(!m.directories.iter().any(|p| p.starts_with(target)));
            assert!(m.files.contains_key(&other.join("reference.txt")));
            assert_eq!(
                m.files.contains_key(&voice.join("reference.txt")),
                target == &trained
            );
        }
        install(&voice, &mut m)?;
        Manifest::load(&paths)?;
        Ok(())
    }
}
