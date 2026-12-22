//! Maintain the detached service's stderr even after its MCP parent exits.
use anyhow::{Context, Result, ensure};
use std::{
    fs::File,
    io::Write,
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    path::Path,
    time::Duration,
};

pub(super) const NAME: &str = "service.log";
const LIMIT: usize = 1024 * 1024;

fn private_file(path: &Path) -> Result<File> {
    let file = File::options()
        .create(true)
        .read(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("open {}", path.display()))?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file()
            && meta.nlink() == 1
            && meta.mode() & 0o077 == 0
            && meta.uid() == rustix::process::geteuid().as_raw(),
        "expected a private log at {}",
        path.display()
    );
    Ok(file)
}

fn rotate(file: &File, dir: &Path) -> Result<()> {
    let len = file.metadata()?.len();
    if len >= LIMIT as u64 {
        // Keep the inode: stderr and any running worker still append to it.
        let mut tail = vec![0; LIMIT];
        file.read_exact_at(&mut tail, len - LIMIT as u64)?;
        let mut backup = private_file(&dir.join(format!("{NAME}.1")))?;
        backup.set_len(0)?;
        backup.write_all(&tail)?;
        file.set_len(0)?;
    }
    Ok(())
}

pub(super) fn open(dir: &Path) -> Result<File> {
    let file = private_file(&dir.join(NAME))?;
    // Bound logs even across repeated startup failures.
    rotate(&file, dir)?;
    Ok(file)
}

pub async fn maintain() -> Result<()> {
    let dir = crate::paths::logs()?;
    let file = private_file(&dir.join(NAME))?;
    let mut warned = false;
    loop {
        tokio::time::sleep(Duration::from_secs(30)).await;
        // A transient backup failure must not discard pending notifications.
        match rotate(&file, &dir) {
            Ok(()) => warned = false,
            Err(e) if !warned => {
                warned = true;
                eprintln!("Cannot rotate service log, will retry: {e:#}");
            }
            Err(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_keeps_one_tail_and_the_open_stderr_descriptor() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let mut stderr = open(dir)?;
        let log = open(dir)?;
        for value in [1, 2] {
            stderr.write_all(&vec![value; LIMIT + 1])?;
            rotate(&log, dir)?;
            assert_eq!(
                std::fs::read(dir.join("service.log.1"))?,
                vec![value; LIMIT]
            );
        }
        stderr.write_all(b"after rotation")?;
        assert_eq!(std::fs::read(dir.join(NAME))?, b"after rotation");
        Ok(())
    }

    #[test]
    fn unsafe_backup_cannot_truncate_either_file() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let log = open(dir)?;
        log.set_len(LIMIT as u64)?;
        let other = dir.join("other");
        std::fs::write(&other, "keep")?;
        std::os::unix::fs::symlink(&other, dir.join("service.log.1"))?;
        assert!(rotate(&log, dir).is_err());
        assert_eq!(log.metadata()?.len(), LIMIT as u64);
        assert_eq!(std::fs::read(other)?, b"keep");
        Ok(())
    }
}
