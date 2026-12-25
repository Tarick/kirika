//! Model identity is independent of the filename and execution backend.
pub const CUSTOM_SMALL: &str = "qwen3-tts-12hz-0.6b-customvoice-q8_0.gguf";
pub const CUSTOM_LARGE: &str = "qwen3-tts-12hz-1.7b-customvoice-q8_0.gguf";
pub const QWEN_FILE: &str = "qwen3-tts-12hz-0.6b-base-q8_0.gguf";
pub const HIGGS_FILE: &str = "higgs-audio-v3-tts-4b-q8_0.gguf";
pub const MULTILINGUAL_FILE: &str = "kokoro-82m-multilingual-q8_0.gguf";
pub const KOKORO_FILE: &str = "kokoro-82m-q8_0.gguf";

// Also used by the client build when validating installation receipts.
pub const CHECKPOINT_FILES: &[&str] = &[
    "config.json",
    "generation_config.json",
    "preprocessor_config.json",
    "model.safetensors",
    "merges.txt",
    "tokenizer_config.json",
    "vocab.json",
    "speech_tokenizer/config.json",
    "speech_tokenizer/model.safetensors",
    "speech_tokenizer/preprocessor_config.json",
];

pub fn dataset_clip(name: &str) -> bool {
    name.strip_suffix(".wav")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

// Both builds read installation records, including the saved model family.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    clap::ValueEnum,
    serde::Serialize,
    serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Family {
    #[default]
    Higgs,
    Kokoro,
    #[serde(rename = "qwen3-tts")]
    #[value(name = "qwen3-tts", alias = "qwen3-tts-0.6b")]
    Qwen,
}

#[cfg(feature = "server")]
pub use catalog::*;

#[cfg(feature = "server")]
mod catalog {
    use super::*;
    use anyhow::{Result, bail, ensure};
    use std::{fs::File, io::Read, path::Path};

    #[derive(Clone, Copy)]
    pub struct Model {
        pub supports_cpu: bool,
        pub id: &'static str,
        pub worker_family: &'static str,
        pub file: &'static str,
        pub directory: &'static str,
        pub sha256: &'static str,
        pub size: u64,
        pub description: &'static str,
        pub license: &'static str,
    }

    pub const MULTILINGUAL: Model = Model {
        file: MULTILINGUAL_FILE,
        sha256: "c6864b5b66e94c83b94c45ad71f6cd1a445f25db19cfc0e59de28c694424ab18",
        size: 932_617_696,
        description: "Kokoro 82M Q8 Multilingual • Japanese dictionary and eSpeak NG data",
        ..*Family::Kokoro.spec()
    };

    // The pinned GGUFs list resources in their metadata. Leave unrecognized
    // layouts to the worker probe, including older external models.
    pub fn has_unidic(path: &Path) -> Result<Option<bool>> {
        let data = header(path)?;
        let contains = |name: &[u8]| data.windows(name.len()).any(|v| v == name);
        Ok(contains(b"g2p/ja.json")
            .then(|| contains(b"unidic/dicrc") && contains(b"unidic/sys.dic")))
    }

    // audio.cpp bundles config.json in recent Qwen GGUFs. Reject known
    // incompatible checkpoints, leaving unrecognized layouts to the worker.
    pub fn check_qwen_instructions(path: &Path, expected: &str) -> Result<()> {
        let data = header(path)?;
        let text = String::from_utf8_lossy(&data);
        let field = |key: &str| {
            text.split(key).skip(1).find_map(|line| {
                line.trim_start()
                    .strip_prefix(':')?
                    .trim_start()
                    .strip_prefix('"')?
                    .split('"')
                    .next()
            })
        };
        if let Some(kind) = field("\"tts_model_type\"") {
            ensure!(kind == expected, "expected Qwen {expected}, got {kind}");
        }
        ensure!(
            field("\"tts_model_size\"") != Some("0b6"),
            "Qwen instruction control requires a 1.7B checkpoint"
        );
        Ok(())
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
        pub const fn spec(self) -> &'static Model {
            match self {
                Self::Higgs => &Model {
                    supports_cpu: true,
                    id: "higgs",
                    worker_family: "higgs_audio_tts",
                    file: HIGGS_FILE,
                    directory: "Higgs-Audio-v3-TTS-4B-GGUF",
                    sha256: "cfa5cc01adcd199dfcf1baf0f610aa474cda83418fd1802aa6defa82d956a0e4",
                    size: 5_095_359_136,
                    description: "Higgs Audio v3 4B Q8 • reference voices and expressive speech",
                    license: "https://huggingface.co/bosonai/higgs-tts-3-4b/blob/main/LICENSE",
                },
                Self::Qwen => &Model {
                    supports_cpu: true,
                    id: "qwen3-tts",
                    worker_family: "qwen3_tts",
                    file: QWEN_FILE,
                    directory: "Qwen3-TTS-12Hz-0.6B-Base-GGUF",
                    sha256: "c7d0e6c9485a25ae1f6a4c0796f0023230a0051c44cbd2bd05d73770f2cce637",
                    size: 1_991_217_728,
                    description: "Qwen3-TTS 0.6B Base Q8 • requires an imported reference voice",
                    license: "https://huggingface.co/Qwen/Qwen3-TTS-12Hz-0.6B-Base",
                },
                Self::Kokoro => &Model {
                    supports_cpu: true,
                    id: "kokoro",
                    worker_family: "kokoro_tts",
                    file: KOKORO_FILE,
                    directory: "Kokoro-82M-GGUF",
                    sha256: "9a4ca6176460cdc8c7845b804c0bbe85a4791ee3ffff568a3fdadbb708c63f47",
                    size: 189_550_976,
                    description: "Kokoro 82M Q8 Compact • no Japanese dictionary • requires eSpeak NG data",
                    license: "https://huggingface.co/hexgrad/Kokoro-82M",
                },
            }
        }

        // audio.cpp writes this tagged GGUF string near the start of the metadata.
        // Bound the probe even for malformed or very large external files. The
        // worker remains authoritative for legacy files without the field.
        pub fn detect(path: &Path) -> Result<Option<Self>> {
            let data = header(path)?;
            if !data.starts_with(b"GGUF") {
                return Ok(None);
            }
            let key = b"audiocpp.model_spec.family";
            let Some(pos) = data.windows(key.len()).position(|v| v == key) else {
                return Ok(None);
            };
            if pos < 8 || data[pos - 8..pos] != (key.len() as u64).to_le_bytes() {
                return Ok(None);
            }
            let rest = &data[pos + key.len()..];
            ensure!(
                rest.len() >= 12 && rest[..4] == 8u32.to_le_bytes(),
                "invalid GGUF family field"
            );
            let len = u64::from_le_bytes(rest[4..12].try_into().unwrap());
            for family in [Self::Higgs, Self::Kokoro, Self::Qwen] {
                let name = family.spec().worker_family;
                if len == name.len() as u64 && rest[12..].starts_with(name.as_bytes()) {
                    return Ok(Some(family));
                }
            }
            bail!("unsupported audio.cpp model family in {}", path.display())
        }

        pub fn check(self, path: &Path) -> Result<()> {
            if let Some(found) = Self::detect(path)? {
                ensure!(
                    found == self,
                    "{} contains {}, expected {}. Select --model-family {} with the matching file",
                    path.display(),
                    found.spec().id,
                    self.spec().id,
                    found.spec().id
                );
            }
            Ok(())
        }
    }
}

#[cfg(all(test, feature = "server"))]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn instruction_modes_reject_mismatched_qwen_variants() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("model.gguf");
        fs::write(
            &path,
            br#"GGUF{"tts_model_type":"custom_voice","tts_model_size":"0b6"}"#,
        )?;
        assert!(check_qwen_instructions(&path, "custom_voice").is_err());
        fs::write(
            &path,
            br#"GGUF{"tts_model_type": "voice_design","tts_model_size": "1b7"}"#,
        )?;
        assert!(check_qwen_instructions(&path, "custom_voice").is_err());
        check_qwen_instructions(&path, "voice_design")
    }

    #[test]
    fn reads_tagged_family_without_trusting_the_filename() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join(HIGGS_FILE);
        let key = b"audiocpp.model_spec.family";
        let mut bytes = b"GGUF".to_vec();
        bytes.resize(24, 0);
        fs::write(&file, &bytes)?;
        assert_eq!(Family::detect(&file)?, None);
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
            assert_eq!(Family::detect(&file)?, Some(family));
        }
        assert!(Family::Higgs.check(&file).is_err());
        Ok(())
    }
}
