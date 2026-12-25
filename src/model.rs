//! Model identity is independent of the filename and execution backend.
pub fn dataset_clip(name: &str) -> bool {
    name.strip_suffix(".wav")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

// Both builds read installation records, including the saved model family.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Family {
    Higgs,
    Kokoro,
    #[serde(rename = "qwen3-tts")]
    #[value(name = "qwen3-tts")]
    Qwen,
}

#[cfg(feature = "server")]
pub use runtime::*;

#[cfg(feature = "server")]
mod runtime {
    use super::*;
    use anyhow::{Context, Result, bail, ensure};
    use std::{fs::File, io::Read, path::Path};

    pub struct FamilySpec {
        pub supports_cpu: bool,
        pub id: &'static str,
        pub worker_family: &'static str,
    }

    // The GGUF resource list identifies the Japanese dictionary.
    pub fn has_unidic(path: &Path) -> Result<Option<bool>> {
        let data = header(path)?;
        let contains = |name: &[u8]| data.windows(name.len()).any(|v| v == name);
        Ok(contains(b"g2p/ja.json")
            .then(|| contains(b"unidic/dicrc") && contains(b"unidic/sys.dic")))
    }

    fn header(path: &Path) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        use std::os::unix::fs::OpenOptionsExt;
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)?;
        ensure!(file.metadata()?.is_file(), "expected a regular model file");
        file.take(64 * 1024).read_to_end(&mut data)?;
        Ok(data)
    }

    impl Family {
        pub fn package(self) -> &'static crate::catalog::Package {
            crate::catalog::builtin(match self {
                Self::Higgs => "higgs",
                Self::Qwen => "qwen-base",
                Self::Kokoro => "kokoro",
            })
        }

        pub const fn spec(self) -> &'static FamilySpec {
            match self {
                Self::Higgs => &FamilySpec {
                    supports_cpu: true,
                    id: "higgs",
                    worker_family: "higgs_audio_tts",
                },
                Self::Qwen => &FamilySpec {
                    supports_cpu: true,
                    id: "qwen3-tts",
                    worker_family: "qwen3_tts",
                },
                Self::Kokoro => &FamilySpec {
                    supports_cpu: true,
                    id: "kokoro",
                    worker_family: "kokoro_tts",
                },
            }
        }

        // audio.cpp writes this tagged GGUF string near the start of the metadata.
        pub fn detect(path: &Path) -> Result<Self> {
            let data = header(path)?;
            ensure!(
                data.starts_with(b"GGUF"),
                "expected GGUF at {}",
                path.display()
            );
            let key = b"audiocpp.model_spec.family";
            let pos = data
                .windows(key.len())
                .position(|v| v == key)
                .context("missing audio.cpp GGUF family tag")?;
            ensure!(
                pos >= 8 && data[pos - 8..pos] == (key.len() as u64).to_le_bytes(),
                "invalid GGUF family key"
            );
            let rest = &data[pos + key.len()..];
            ensure!(
                rest.len() >= 12 && rest[..4] == 8u32.to_le_bytes(),
                "invalid GGUF family field"
            );
            let len = u64::from_le_bytes(rest[4..12].try_into().unwrap());
            for family in [Self::Higgs, Self::Kokoro, Self::Qwen] {
                let name = family.spec().worker_family;
                if len == name.len() as u64 && rest[12..].starts_with(name.as_bytes()) {
                    return Ok(family);
                }
            }
            bail!("unsupported audio.cpp model family in {}", path.display())
        }

        pub fn check(self, path: &Path) -> Result<()> {
            let found = Self::detect(path)?;
            ensure!(
                found == self,
                "{} contains {}, expected {}",
                path.display(),
                found.spec().id,
                self.spec().id
            );
            Ok(())
        }
    }
}

#[cfg(all(test, feature = "server"))]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn reads_tagged_family_without_trusting_the_filename() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join(&Family::Higgs.package().filename);
        let key = b"audiocpp.model_spec.family";
        let mut bytes = b"GGUF".to_vec();
        bytes.resize(24, 0);
        fs::write(&file, &bytes)?;
        assert!(Family::detect(&file).is_err());
        bytes.extend((key.len() as u64).to_le_bytes());
        bytes.extend(key);
        bytes.extend(8u32.to_le_bytes());
        fs::write(&file, &bytes)?;
        assert!(Family::detect(&file).is_err());
        for family in [Family::Higgs, Family::Kokoro, Family::Qwen] {
            let mut tagged = bytes.clone();
            let name = family.spec().worker_family;
            tagged.extend((name.len() as u64).to_le_bytes());
            tagged.extend(name.as_bytes());
            fs::write(&file, tagged)?;
            assert_eq!(Family::detect(&file)?, family);
        }
        assert!(Family::Higgs.check(&file).is_err());
        Ok(())
    }
}
