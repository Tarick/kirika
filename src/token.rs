//! The per-user HTTP credential is separate from model configuration.
use anyhow::{Context, Result, ensure};
#[cfg(feature = "server")]
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use std::{fs, os::unix::fs::PermissionsExt, path::Path};

const NAME: &str = "token";

pub fn default_path(dir: &Path) -> std::path::PathBuf {
    dir.join(NAME)
}

pub fn read_file(path: &Path) -> Result<String> {
    let meta = fs::symlink_metadata(path).with_context(|| {
        format!(
            "cannot access Kirika token at {}. Provide the server's token with --token-file",
            path.display()
        )
    })?;
    ensure!(
        meta.is_file() && meta.permissions().mode() & 0o077 == 0,
        "expected a private regular file at {} with permissions 0600",
        path.display()
    );
    let secret = fs::read_to_string(path)?;
    let token = secret.trim_end();
    ensure!(
        token.len() == 43
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
        "invalid Kirika token file"
    );
    Ok(token.to_owned())
}

#[cfg(feature = "server")]
pub fn load_or_create(dir: &Path) -> Result<String> {
    use std::io::Write;
    use tempfile::NamedTempFile;

    let path = default_path(dir);
    if !path.try_exists()? {
        let mut secret = [0; 32];
        getrandom::fill(&mut secret)?;
        let mut tmp = NamedTempFile::new_in(dir)?;
        writeln!(tmp, "{}", URL_SAFE_NO_PAD.encode(secret))?;
        tmp.persist_noclobber(&path)
            .context("create private Kirika token")?;
        crate::setup::written(&path, crate::setup::Kind::Personal, true);
        eprintln!("Created credential at {}", path.display());
    }
    read_file(&path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "server")]
    #[test]
    fn creates_a_private_stable_token() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let first = load_or_create(dir.path())?;
        assert_eq!(URL_SAFE_NO_PAD.decode(&first)?.len(), 32);
        assert_eq!(load_or_create(dir.path())?, first);
        let path = dir.path().join(NAME);
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        fs::write(&path, "")?;
        assert!(load_or_create(dir.path()).is_err());
        assert_eq!(fs::metadata(&path)?.len(), 0);
        Ok(())
    }

    #[test]
    fn client_requires_an_existing_private_token() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = default_path(dir.path());
        assert!(read_file(&path).is_err());
        assert!(!path.exists());
        let secret = "x".repeat(43);
        fs::write(&path, format!("{secret}\n"))?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        assert_eq!(read_file(&path)?, secret);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
        assert!(read_file(&path).is_err());
        #[cfg(feature = "server")]
        assert!(load_or_create(dir.path()).is_err());
        Ok(())
    }
}
