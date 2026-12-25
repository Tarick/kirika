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
            if let Some(models) = doc.get_mut("models").and_then(toml::Value::as_array_mut) {
                for entry in models {
                    if let Some(path) = entry.get_mut("path")
                        && let Some(dest) =
                            path.as_str().and_then(|old| changes.get(Path::new(old)))
                    {
                        *path = dest.to_str().context("invalid model path")?.into();
                        changed = true;
                    }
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
        let snapshot = e.maintenance_snapshot(path)?;
        let dest = match e.kind {
            Kind::Binary => n.executable.clone(),
            Kind::Partial => unreachable!(),
            Kind::Marker => n.data.join("bin/.kirika-home"),
            Kind::Model => new.models_dir.join(path.strip_prefix(&old.models_dir)?),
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
        copies.push((path.clone(), dest, snapshot));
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
    ensure!(
        o.common.yes || confirm("Proceed with migration?")?,
        "cancelled"
    );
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
    // Carry user additions across a home move without taking ownership.
    let catalog = p.config.join("models.toml");
    if home && !absent(&catalog)? {
        let dest = new.paths.config.join("models.toml");
        let snapshot = manifest::Entry::read(&catalog, Kind::Personal)?;
        new.mkdir(dest.parent().unwrap())?;
        copy(&catalog, &dest, &snapshot)?;
    }
    for (src, dest, snapshot) in &copies {
        new.mkdir(dest.parent().unwrap())?;
        copy(src, dest, snapshot)?;
        let original = new.files.remove(src).unwrap();
        new.record(dest, original.kind)?;
        let copied = new.files.get_mut(dest).unwrap();
        ensure!(copied.digest == snapshot.digest, "copy changed");
        // Keep the import digest so a later purge still protects edited transcripts.
        copied.digest = original.digest;
    }
    if let Some(model) = &new.model
        && let Some(dest) = changes.get(model)
    {
        new.model = Some(dest.clone());
    }
    if home {
        rewrite(&mut new, &changes)?;
    }
    for (src, _, snapshot) in &copies {
        snapshot.check(src)?;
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
                local: crate::cli::setup::Local {
                    systemd: service,
                    ..Default::default()
                },
                common: Common {
                    codex: agents.contains("codex"),
                    claude: agents.contains("claude"),
                    ..Default::default()
                },
                ..Default::default()
            },
        )?;
        if service {
            // Installation already enabled and started the relocated unit.
            restart.cancel();
            integrations::ready(&new)?;
        }
    }
    for (src, _, snapshot) in copies {
        snapshot.remove(&src)?;
    }
    if home {
        for (path, e) in &old.files {
            if e.kind == Kind::Shortcut {
                e.remove(path)?;
            }
        }
        integrations::shortcut(&mut new)?;
        old.files.clear();
        old.cleanup()?;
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
    fn home_move_preserves_edited_training_rows_and_their_purge_protection() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let p = Paths::at(Some(tmp.path().join("app")))?;
        let mut m = Manifest::fresh(p.clone())?;
        m.portable = true;
        let voices = p.data.join("voices");
        for path in [&p.state, &voices, p.executable.parent().unwrap()] {
            m.mkdir(path)?;
        }
        fs::copy("/bin/true", &p.executable)?;
        m.record(&p.executable, Kind::Binary)?;
        let staging = tempfile::tempdir_in(&voices)?;
        let dataset = staging.path().join("dataset");
        fs::create_dir(&dataset)?;
        fs::write(dataset.join("train.jsonl"), "original rows")?;
        fs::write(dataset.join("0001.wav"), b"recording")?;
        manifest::publish_import(staging.path(), &voices.join("demo"), Some(&mut m))?;

        let catalog = p.config.join("models.toml");
        fs::create_dir_all(&p.config)?;
        fs::write(&catalog, "[models]")?;
        let dir = voices.join("demo/dataset");
        let rows = dir.join("train.jsonl");
        let edited = r#"{"audio":"0001.wav","text":"Corrected","ref_audio":"../reference.wav"}"#;
        let mut replacement = tempfile::NamedTempFile::new_in(&dir)?;
        replacement.write_all(edited.as_bytes())?;
        replacement.persist(&rows)?;
        let dest = tmp.path().join("moved");
        relocate(
            &p,
            &Options {
                move_home: Some(dest.clone()),
                common: Common {
                    yes: true,
                    ..Default::default()
                },
                ..Default::default()
            },
        )?;
        assert!(!rows.exists());
        assert_eq!(
            fs::read(&catalog)?,
            fs::read(dest.join("config/models.toml"))?
        );
        let moved = dest.join("voices/demo/dataset");
        let rows = moved.join("train.jsonl");
        let m = Manifest::load(&Paths::at(Some(dest))?)?;
        assert_eq!(fs::read_to_string(&rows)?, edited);
        m.files[&rows].maintenance_snapshot(&rows)?;
        assert!(m.files[&rows].check(&rows).is_err());
        let clip = moved.join("0001.wav");
        m.files[&clip].check(&clip)?;
        Ok(())
    }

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
            common: Common {
                yes: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let err = relocate(&p, &options).unwrap_err();
        assert!(err.to_string().contains("active Kirika worker"));
        assert!(!dest.exists());
        assert!(Manifest::load(&p)?.integrations.contains("codex"));
        Ok(())
    }

    fn weight_move_fixture(root: &Path) -> Result<Paths> {
        let p = Paths::at(Some(root.join("app")))?;
        let mut m = Manifest::fresh(p.clone())?;
        m.portable = true;
        let models = m.models_dir.clone();
        for dir in [&p.config, &p.state, &models, p.executable.parent().unwrap()] {
            m.mkdir(dir)?;
        }
        fs::copy("/bin/true", &p.executable)?;
        m.record(&p.executable, Kind::Binary)?;
        let higgs = &crate::catalog::builtin("higgs").filename;
        let kokoro = &crate::catalog::builtin("kokoro").filename;
        let model = models.join(higgs);
        fs::write(&model, b"test weights")?;
        m.record(&model, Kind::Model)?;
        m.model = Some(model.clone());
        let second = models.join(kokoro);
        fs::write(&second, b"kokoro weights")?;
        m.record(&second, Kind::Model)?;
        let config = p.config.join("config.toml");
        fs::write(
            &config,
            format!(
                "model = {model:?}\n[[models]]\nid='compact'\nfamily='kokoro'\npath={second:?}\n"
            ),
        )?;
        m.record(&config, Kind::Personal)?;
        m.save()?;
        Ok(p)
    }

    #[test]
    fn move_weights_rejects_collisions_without_changing_either_file() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let p = weight_move_fixture(tmp.path())?;
        let dest = tmp.path().join("shared");
        fs::create_dir(&dest)?;
        let higgs = &crate::catalog::builtin("higgs").filename;
        fs::write(dest.join(higgs), b"existing")?;
        let options = Options {
            move_models: Some(dest.clone()),
            common: Common {
                yes: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let err = relocate(&p, &options).unwrap_err();
        assert!(err.to_string().contains("destination exists"));
        assert_eq!(fs::read(dest.join(higgs))?, b"existing");
        assert_eq!(
            fs::read(p.data.join("models").join(higgs))?,
            b"test weights"
        );
        Ok(())
    }

    #[test]
    fn move_weights_keeps_other_files_and_updates_model_paths() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let p = weight_move_fixture(tmp.path())?;
        let models = p.data.join("models");
        let dest = tmp.path().join("shared");
        fs::create_dir(&dest)?;
        let higgs = &crate::catalog::builtin("higgs").filename;
        let kokoro = &crate::catalog::builtin("kokoro").filename;
        let nested = Path::new("catalog/snapshot/base/codec/weights.safetensors");
        let mut m = Manifest::load(&p)?;
        let asset = models.join(nested);
        m.mkdir(asset.parent().unwrap())?;
        fs::write(&asset, b"codec")?;
        m.record(&asset, Kind::Model)?;
        m.save()?;
        fs::write(dest.join("other.gguf"), b"unrelated")?;
        let options = Options {
            move_models: Some(dest.clone()),
            common: Common {
                yes: true,
                ..Default::default()
            },
            ..Default::default()
        };
        relocate(&p, &options)?;
        let m = Manifest::load(&p)?;
        assert!(m.shared_model());
        assert_eq!(fs::read(dest.join(nested))?, b"codec");
        assert!(!asset.exists());
        assert!(!models.join(higgs).exists() && !models.join(kokoro).exists());
        assert_eq!(fs::read(dest.join(kokoro))?, b"kokoro weights");
        assert_eq!(m.model, Some(dest.join(higgs)));
        assert_eq!(fs::read(dest.join(higgs))?, b"test weights");
        assert_eq!(fs::read(dest.join("other.gguf"))?, b"unrelated");
        let config: toml::Value =
            toml::from_str(&fs::read_to_string(p.config.join("config.toml"))?)?;
        assert_eq!(config["model"].as_str(), dest.join(higgs).to_str());
        assert_eq!(
            config["models"][0]["path"].as_str(),
            dest.join(kokoro).to_str()
        );
        Ok(())
    }
}
