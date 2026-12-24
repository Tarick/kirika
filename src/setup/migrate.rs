//! Copy and verify before switching paths. A failed copy never consumes its
//! source. External GGUFs, recordings and other untracked files stay put.
use super::*;
use std::collections::BTreeMap;

fn copy(src: &Path, dest: &Path, entry: &manifest::Entry) -> Result<()> {
    if let Some(link) = entry.digest.strip_prefix("link:") {
        std::os::unix::fs::symlink(link, dest)?;
    } else {
        let mut file = tempfile::NamedTempFile::new_in(dest.parent().unwrap())?;
        io::copy(&mut fs::File::open(src)?, &mut file)?;
        file.as_file().set_permissions(fs::Permissions::from_mode(
            src.metadata()?.permissions().mode() & 0o777,
        ))?;
        file.as_file().sync_all()?;
        ensure!(
            hash(file.path())? == entry.digest,
            "copy verification failed"
        );
        file.persist_noclobber(dest)?;
    }
    Ok(())
}

fn rewrite(m: &mut Manifest, changes: &BTreeMap<PathBuf, PathBuf>) -> Result<()> {
    for file in ["config.toml", crate::client::SETTINGS_FILE] {
        let path = m.paths.config.join(file);
        if absent(&path)? {
            continue;
        }
        let text = fs::read_to_string(&path)?;
        let mut changed = false;
        let data = if file == "config.toml" {
            let mut doc: toml::Table = toml::from_str(&text)?;
            for key in [
                "model",
                "engine",
                "vulkan_engine",
                "cuda_engine",
                "voice_dir",
            ] {
                if let Some(old) = doc.get(key).and_then(|v| v.as_str())
                    && let Some(new) = changes.get(Path::new(old))
                {
                    doc.insert(key.into(), new.to_str().context("invalid path")?.into());
                    changed = true;
                }
            }
            toml::to_string_pretty(&doc)?
        } else {
            let mut doc: serde_json::Value = serde_json::from_str(&text)?;
            if let Some(old) = doc["token_file"].as_str()
                && let Some(new) = changes.get(Path::new(old))
            {
                doc["token_file"] = serde_json::json!(new);
                changed = true;
            }
            serde_json::to_string_pretty(&doc)?
        };
        if changed {
            m.may_replace(&path, Kind::Personal)?;
            let mut f = tempfile::NamedTempFile::new_in(&m.paths.config)?;
            f.write_all(data.as_bytes())?;
            f.persist(&path)?;
            m.record(&path, Kind::Personal)?;
        }
    }
    Ok(())
}

pub fn relocate(p: &Paths, o: &Options) -> Result<()> {
    let _guard = Manifest::lock(p)?;
    let mut old = Manifest::load(p)?;
    let mut new = old.clone();
    let home = o.move_home.is_some();
    ensure!(
        !old.files.values().any(|e| e.kind == Kind::Partial),
        "complete interrupted downloads before migration"
    );
    if let Some(dir) = &o.move_home {
        let target = paths::absolute(dir)?;
        ensure!(absent(&target)?, "choose a new installation directory");
        ensure!(
            ![&p.data, &p.state, &p.config, &p.cache, &old.models_dir]
                .iter()
                .any(|root| target.starts_with(root)),
            "destination must be outside the existing installation"
        );
        new.paths = Paths::at(Some(target))?;
        new.directories.retain(|path| {
            path.starts_with(&old.models_dir) && old.models_dir != p.data.join("models")
        });
        if old.models_dir == p.data.join("models") {
            new.models_dir = new.paths.data.join("models");
        }
        for name in [
            "config.toml",
            crate::client::SETTINGS_FILE,
            "token",
            "notifications.toml",
        ] {
            let path = p.config.join(name);
            ensure!(
                absent(&path)? || old.files.contains_key(&path),
                "unmanaged {}, migrate it manually first",
                path.display()
            );
        }
    } else if let Some(dir) = &o.move_models {
        ensure!(
            old.files.values().any(|e| e.kind == Kind::Model),
            "no downloaded model to move (external models are never moved)"
        );
        ensure!(
            !old.shared_model(),
            "shared models remain in place, use --model to select an existing file"
        );
        new.models_dir = paths::absolute(dir)?;
        ensure!(
            old.models_dir != new.models_dir,
            "already using this models directory"
        );
    }
    let n = &new.paths;
    let mut changes = BTreeMap::new();
    let mut copies = Vec::new();
    let mut size = 0;
    for (path, e) in &old.files {
        if !home && e.kind != Kind::Model {
            continue;
        }
        e.check(path)?;
        let dest = match e.kind {
            Kind::Binary => n.executable.clone(),
            Kind::Partial => unreachable!(),
            Kind::Marker => n.data.join("bin/.kirika-home"),
            Kind::Model => new
                .models_dir
                .join(path.file_name().context("invalid weight filename")?),
            Kind::Personal | Kind::Lock => n.config.join(path.strip_prefix(&p.config)?),
            Kind::Log => n.logs.join(path.strip_prefix(&p.logs)?),
            Kind::Cache => n.cache.join(path.strip_prefix(&p.cache)?),
            Kind::Shortcut | Kind::Completion | Kind::Skill | Kind::Service => continue,
            Kind::Import | Kind::Worker | Kind::Voice => n.data.join(path.strip_prefix(&p.data)?),
        };
        if dest == *path {
            continue;
        }
        ensure!(absent(&dest)?, "destination exists: {}", dest.display());
        if e.kind == Kind::Voice {
            changes.insert(path.parent().unwrap().into(), dest.parent().unwrap().into());
        }
        size += path.symlink_metadata()?.len();
        changes.insert(path.clone(), dest.clone());
        copies.push((path.clone(), dest));
    }
    let target = if home {
        new.paths.data.clone()
    } else {
        new.models_dir.clone()
    };
    let parent = target
        .ancestors()
        .find(|d| d.is_dir())
        .context("missing destination filesystem")?;
    let stat = rustix::fs::statvfs(parent)?;
    ensure!(
        stat.f_bavail.saturating_mul(stat.f_frsize) >= size,
        "not enough space to migrate {size} bytes"
    );
    eprintln!(
        "Move {} managed files ({size} bytes) to {}",
        copies.len(),
        target.display()
    );
    ensure!(o.yes || confirm("Proceed with migration?")?, "cancelled");
    let service = old.files.values().any(|e| e.kind == Kind::Service);
    let agents = old.integrations.clone();
    let (mut restart, worker) = pause_and_lock(&old)?;
    new.mkdir(&target)?;
    let state = new.paths.state.clone();
    new.mkdir(&state)?;
    let _dest_guard = if home {
        Some(Manifest::lock(&new.paths)?)
    } else {
        None
    };
    for (src, dest) in &copies {
        new.mkdir(dest.parent().unwrap())?;
        copy(src, dest, &old.files[src])?;
        let entry = new.files.remove(src).unwrap();
        new.record(dest, entry.kind)?;
        ensure!(new.files[dest].digest == entry.digest, "copy changed");
    }
    if let Some(model) = &new.model
        && let Some(dest) = changes.get(model)
    {
        new.model = Some(dest.clone());
    }
    if home {
        rewrite(&mut new, &changes)?;
    }
    for (src, _) in &copies {
        old.files[src].check(src)?;
    }
    if !home {
        rewrite(&mut new, &changes)?;
    }
    if home {
        new.files.retain(|_, e| e.kind != Kind::Shortcut);
        new.integrations.clear();
        new.marker()?;
    }
    new.save()?;
    // Run the relocated binary before switching external launchers.
    checked(
        Command::new(&new.paths.executable)
            .env_remove("KIRIKA_HOME")
            .arg("paths")
            .arg("--json")
            .stdout(std::process::Stdio::null()),
    )?;
    if home {
        if service || !agents.is_empty() {
            integrations::detach(&mut old)?;
        }
        integrations::install(
            &mut new,
            &Options {
                systemd: service,
                codex: agents.contains("codex"),
                claude: agents.contains("claude"),
                ..Default::default()
            },
        )?;
        if service {
            // Installation already enabled and started the relocated unit.
            restart.cancel();
            integrations::ready(&new)?;
        }
        for (path, e) in &old.files {
            if e.kind == Kind::Shortcut || changes.contains_key(path) {
                e.remove(path)?;
            }
        }
        integrations::shortcut(&mut new)?;
        old.files.clear();
        old.cleanup()?;
    } else {
        // Moving only weights leaves the executable and all launchers in place.
        for (src, _) in copies {
            old.files[&src].remove(&src)?;
        }
    }
    drop(worker);
    restart.resume()?;
    eprintln!(
        "Migration complete. Executable: {}",
        new.paths.executable.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_worker_preserves_agent_registration_and_destination() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let p = Paths::at(Some(tmp.path().join("app")))?;
        let mut m = Manifest::fresh(p.clone())?;
        m.mkdir(&p.state)?;
        m.mkdir(&p.config)?;
        m.integrations.insert("codex".into());
        let lock = fs::File::create(p.config.join("worker.lock"))?;
        lock.try_lock()?;
        m.save()?;
        let dest = tmp.path().join("new");
        let options = Options {
            move_home: Some(dest.clone()),
            yes: true,
            ..Default::default()
        };
        let err = relocate(&p, &options).unwrap_err();
        assert!(err.to_string().contains("active Kirika worker"));
        assert!(!dest.exists());
        assert!(Manifest::load(&p)?.integrations.contains("codex"));
        Ok(())
    }

    #[test]
    fn move_weights_checks_collision_and_keeps_other_files() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let p = Paths::at(Some(tmp.path().join("app")))?;
        let mut m = Manifest::fresh(p.clone())?;
        m.portable = true;
        let models = m.models_dir.clone();
        for dir in [&p.config, &p.state, &models, p.executable.parent().unwrap()] {
            m.mkdir(dir)?;
        }
        fs::copy("/bin/true", &p.executable)?;
        m.record(&p.executable, Kind::Binary)?;
        let model = models.join(HIGGS_FILE);
        fs::write(&model, b"test weights")?;
        m.record(&model, Kind::Model)?;
        m.model = Some(model.clone());
        let second = models.join(KOKORO_FILE);
        fs::write(&second, b"kokoro weights")?;
        m.record(&second, Kind::Model)?;
        let config = p.config.join("config.toml");
        fs::write(&config, format!("model = {model:?}\n"))?;
        m.record(&config, Kind::Personal)?;
        m.save()?;
        let dest = tmp.path().join("shared");
        fs::create_dir(&dest)?;
        fs::write(dest.join("other.gguf"), b"unrelated")?;
        fs::write(dest.join(HIGGS_FILE), b"existing")?;
        let options = Options {
            move_models: Some(dest.clone()),
            yes: true,
            ..Default::default()
        };
        assert!(relocate(&p, &options).is_err());
        assert_eq!(fs::read(dest.join(HIGGS_FILE))?, b"existing");
        assert!(model.exists());
        fs::remove_file(dest.join(HIGGS_FILE))?;
        relocate(&p, &options)?;
        let m = Manifest::load(&p)?;
        assert!(m.shared_model());
        assert!(!model.exists() && !second.exists());
        assert_eq!(fs::read(dest.join(KOKORO_FILE))?, b"kokoro weights");
        assert_eq!(m.model, Some(dest.join(HIGGS_FILE)));
        assert_eq!(fs::read(dest.join(HIGGS_FILE))?, b"test weights");
        assert_eq!(fs::read(dest.join("other.gguf"))?, b"unrelated");
        assert!(fs::read_to_string(config)?.contains("shared/"));
        Ok(())
    }
}
