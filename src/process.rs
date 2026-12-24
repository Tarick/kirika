//! Child lifetime and the server's private worker socket files.
#[cfg(feature = "server")]
use anyhow::{Result, ensure};
use std::{env, ffi::OsStr, io};
#[cfg(feature = "server")]
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
};
use tokio::process::Command;

pub fn child(program: impl AsRef<OsStr>) -> Command {
    let mut cmd = Command::new(program);
    cmd.kill_on_drop(true);
    // kill_on_drop handles cancellation, but no Rust destructor runs on SIGKILL.
    // Kirika spawns children on the current-thread Tokio runtime.
    #[cfg(target_os = "linux")]
    {
        let parent = std::process::id() as libc::pid_t;
        // SAFETY: Between fork and exec use only the Linux process-control
        // calls and errno. Do not allocate, log, or acquire locks here.
        unsafe {
            cmd.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                // If the parent died before prctl, no signal would be delivered.
                if libc::getppid() != parent {
                    return Err(io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
    }
    cmd
}

pub fn pipewire_child(program: &str) -> Command {
    let mut cmd = child(program);
    // MCP hosts can omit the desktop session environment. Keep the fallback
    // local to PipeWire tools so it never changes worker or application paths.
    if env::var_os("PIPEWIRE_RUNTIME_DIR").is_none() && env::var_os("XDG_RUNTIME_DIR").is_none() {
        let uid = rustix::process::geteuid().as_raw();
        cmd.env("PIPEWIRE_RUNTIME_DIR", format!("/run/user/{uid}"));
    }
    cmd
}

#[cfg(feature = "server")]
pub struct WorkerDir(PathBuf);

#[cfg(feature = "server")]
impl WorkerDir {
    pub fn open() -> Result<Self> {
        let root = env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && p.is_dir())
            .unwrap_or_else(env::temp_dir);
        let lock = fs::metadata(crate::xdg("XDG_CONFIG_HOME", ".config")?.join("worker.lock"))?;
        // The lock remains held across all worker launches. Reuse its identity
        // to find stale files without scanning other users' or instances' sockets.
        let path = root.join(format!("kirika-{:x}-{:x}", lock.dev(), lock.ino()));
        Self::prepare(path)
    }

    fn prepare(path: PathBuf) -> Result<Self> {
        match fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                let meta = path.symlink_metadata()?;
                // SAFETY: geteuid takes no arguments and has no preconditions.
                let uid = unsafe { libc::geteuid() };
                ensure!(
                    meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 == 0,
                    "unsafe Kirika runtime directory: {}",
                    path.display()
                );
                Self::clear(&path)?;
            }
            Err(e) => return Err(e.into()),
        }
        Ok(Self(path))
    }

    fn clear(path: &Path) -> io::Result<()> {
        for file in ["worker.sock", "worker.json"] {
            match fs::remove_file(path.join(file)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

#[cfg(feature = "server")]
impl Drop for WorkerDir {
    fn drop(&mut self) {
        let _ = Self::clear(&self.0);
        let _ = fs::remove_dir(&self.0);
    }
}

#[cfg(all(test, feature = "server"))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn reuse_clears_only_the_workers_own_files() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("runtime");
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        let socket = path.join("worker.sock");
        let config = path.join("worker.json");
        let unrelated = path.join("keep");
        // The live test uses an actual socket. Keep the unit suite offline.
        fs::write(&socket, "stale")?;
        fs::write(&config, "stale")?;
        fs::write(&unrelated, "other")?;
        let dir = WorkerDir::prepare(path.clone())?;
        assert!(!socket.exists() && !config.exists());
        fs::write(&config, "new")?;
        drop(dir);
        assert!(!config.exists());
        assert_eq!(fs::read_to_string(unrelated)?, "other");
        Ok(())
    }

    #[test]
    fn refuses_symlink_or_shared_directory_before_cleanup() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("runtime");
        let link = tmp.path().join("redirect");
        fs::create_dir(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        fs::write(path.join("worker.json"), "keep")?;
        symlink(&path, &link)?;
        assert!(WorkerDir::prepare(path.clone()).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        assert!(WorkerDir::prepare(link).is_err());
        assert!(path.join("worker.json").is_file());
        Ok(())
    }
}
