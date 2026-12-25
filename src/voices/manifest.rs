//! Provenance lives beside each pair, so adding an expression never rewrites
//! the identity, a user's transcript or previously installed metadata.
use super::EMOTIONS;
use crate::{setup, validate_text};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{fs, io::Write, os::unix::fs::OpenOptionsExt, path::Path};

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Origin {
    Recording,
    Design {
        designer: String,
        description: String,
        seed: u32,
    },
    Generated {
        generator: String,
        seed: u32,
    },
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Manifest {
    version: u32,
    pub language: String,
    pub emotion: String,
    pub origin: Origin,
}

impl Manifest {
    pub fn write(dir: &Path, language: &str, emotion: &str, origin: Origin) -> Result<()> {
        let value = Self {
            version: 1,
            language: language.into(),
            emotion: emotion.into(),
            origin,
        };
        value.validate()?;
        let text = toml::to_string_pretty(&value)?;
        ensure!(text.len() <= 65536, "voice description too long");
        let mut file = fs::File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.join("voice.toml"))?;
        file.write_all(text.as_bytes())?;
        Ok(())
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.version == 1,
            "unsupported voice manifest version {}",
            self.version
        );
        ensure!(
            matches!(self.emotion.as_str(), "neutral" | "unknown")
                || EMOTIONS.contains(&self.emotion.as_str()),
            "invalid reference emotion"
        );
        crate::speech::language_name(&self.language).map_err(anyhow::Error::msg)?;
        if let Origin::Design { description, .. } = &self.origin {
            validate_text(description)?;
        }
        Ok(())
    }

    pub fn read(dir: &Path) -> Result<Option<Self>> {
        let path = dir.join("voice.toml");
        if setup::absent(&path)? {
            return Ok(None);
        }
        let text = crate::doctor::files::read_text(&path, 65536)?;
        let value: Self = toml::from_str(&text).context("invalid voice.toml")?;
        value.validate()?;
        Ok(Some(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_and_versioned_references_coexist() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        assert!(Manifest::read(dir)?.is_none());
        Manifest::write(dir, "ja", "neutral", Origin::Recording)?;
        assert_eq!(Manifest::read(dir)?.unwrap().language, "ja");
        assert!(Manifest::write(dir, "en", "happy", Origin::Recording).is_err());
        let file = dir.join("voice.toml");
        fs::write(
            &file,
            fs::read_to_string(&file)?.replace("version = 1", "version = 2"),
        )?;
        assert!(Manifest::read(dir).is_err());
        Ok(())
    }
}
