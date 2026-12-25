//! Location selection is process-wide, before dispatch (including stdio MCP).
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    env,
    path::{Component, Path, PathBuf},
    sync::OnceLock,
};

static HOME: OnceLock<PathBuf> = OnceLock::new();

pub fn absolute(path: &Path) -> Result<PathBuf> {
    ensure!(!path.as_os_str().is_empty(), "empty installation path");
    let path = std::path::absolute(path)?;
    ensure!(
        path.parent().is_some() && !path.components().any(|c| c == Component::ParentDir),
        "use a dedicated directory without '..': {}",
        path.display()
    );
    Ok(path)
}

pub fn resolve(choice: Option<PathBuf>) -> Result<Option<PathBuf>> {
    let exe = env::current_exe()?;
    // current_exe resolves the optional ~/.local/bin shortcut on Linux.
    let adjacent = exe
        .parent()
        .and_then(Path::parent)
        .filter(|p| {
            exe == p.join("bin/kirika")
                && (p.join("state/installation.json").symlink_metadata().is_ok()
                    || p.join("bin/.kirika-home").symlink_metadata().is_ok())
        })
        .map(Path::to_owned);
    Ok(choice
        .or_else(|| env::var_os("KIRIKA_HOME").map(PathBuf::from))
        .or(adjacent))
}

pub fn select(choice: Option<PathBuf>) -> Result<()> {
    if let Some(path) = choice {
        HOME.set(absolute(&path)?).expect("select home once");
    }
    Ok(())
}

pub fn home() -> Option<&'static PathBuf> {
    HOME.get()
}

pub fn standard(key: &str, fallback: &str) -> Result<PathBuf> {
    env::var_os(key)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(fallback)))
        .context("set HOME or the appropriate XDG directory")
}

pub fn xdg(key: &str, fallback: &str) -> Result<PathBuf> {
    if let Some(root) = home() {
        return Ok(match key {
            "XDG_DATA_HOME" => root.clone(),
            "XDG_CONFIG_HOME" => root.join("config"),
            "XDG_CACHE_HOME" => root.join("cache"),
            "XDG_STATE_HOME" => root.join("state"),
            _ => anyhow::bail!("unexpected directory {key}"),
        });
    }
    Ok(standard(key, fallback)?.join("kirika"))
}

pub fn logs() -> Result<PathBuf> {
    home()
        .map(|h| Ok(h.join("logs")))
        .unwrap_or_else(|| xdg("XDG_STATE_HOME", ".local/state"))
}

pub fn shortcut() -> Result<PathBuf> {
    Ok(
        PathBuf::from(env::var_os("HOME").context("set HOME for the command shortcut")?)
            .join(".local/bin/kirika"),
    )
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Paths {
    pub home: Option<PathBuf>,
    pub executable: PathBuf,
    pub config: PathBuf,
    pub data: PathBuf,
    pub state: PathBuf,
    pub logs: PathBuf,
    pub cache: PathBuf,
}

impl Paths {
    pub fn current() -> Result<Self> {
        Self::at(home().cloned())
    }
    pub fn at(root: Option<PathBuf>) -> Result<Self> {
        if let Some(dir) = &root {
            return Ok(Self {
                executable: dir.join("bin/kirika"),
                config: dir.join("config"),
                data: dir.clone(),
                state: dir.join("state"),
                logs: dir.join("logs"),
                cache: dir.join("cache"),
                home: root,
            });
        }
        let executable = shortcut()?;
        Ok(Self {
            home: root,
            executable,
            config: xdg("XDG_CONFIG_HOME", ".config")?,
            data: xdg("XDG_DATA_HOME", ".local/share")?,
            state: xdg("XDG_STATE_HOME", ".local/state")?,
            logs: logs()?,
            cache: xdg("XDG_CACHE_HOME", ".cache")?,
        })
    }
    pub fn manifest(&self) -> PathBuf {
        self.state.join("installation.json")
    }
}
