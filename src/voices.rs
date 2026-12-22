//! Only the desktop reads reference files. A running service keeps the same
//! set of presets through worker restarts.
use crate::{
    audio,
    speech::{Speech, voice_name},
    validate_text, xdg,
};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

pub const EMOTIONS: &[&str] = &["happy", "angry", "sad", "surprised", "fearful", "disgusted"];

#[derive(Serialize)]
pub struct Reference {
    pub voice_ref: PathBuf,
    pub reference_text: String,
}

impl Reference {
    pub fn load(dir: &Path) -> Result<Self> {
        let voice_ref = dir.join("reference.wav");
        let transcript = dir.join("reference.txt");
        for path in [&voice_ref, &transcript] {
            let metadata = path
                .symlink_metadata()
                .with_context(|| format!("read {}", path.display()))?;
            ensure!(metadata.is_file(), "expected a regular reference file");
        }
        audio::validate_reference(&voice_ref)?;
        let script = fs::read_to_string(transcript)?;
        validate_text(&script).context("invalid reference transcript")?;
        Ok(Self {
            voice_ref: voice_ref.canonicalize()?,
            reference_text: script.trim().to_owned(),
        })
    }
}

pub struct Library {
    pub default_voice: String,
    pub presets: BTreeMap<String, Reference>,
}

/// Safe for remote discovery. Keep paths and transcripts out of the API.
#[derive(Serialize)]
pub struct VoiceList {
    pub default_voice: String,
    pub voices: Vec<String>,
}

impl Library {
    pub fn single(dir: &Path) -> Result<Self> {
        // Older configurations can point to an arbitrary directory.
        let default_voice = dir
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| voice_name(n).ok())
            .unwrap_or_else(|| "default".into());
        let reference = Reference::load(dir).context("load default voice")?;
        Ok(Self {
            presets: BTreeMap::from([(default_voice.clone(), reference)]),
            default_voice,
        })
    }

    pub fn discover(default: &Path) -> Result<Self> {
        let root = xdg("XDG_DATA_HOME", ".local/share")?.join("voices");
        Self::load(default, &root)
    }

    fn load(default: &Path, root: &Path) -> Result<Self> {
        let mut library = Self::single(default)?;
        Self::add_variants(&mut library.presets, &library.default_voice, default);
        let entries = match fs::read_dir(root) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(library),
            Err(err) => return Err(err).context("read voices directory"),
        };
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().and_then(|n| voice_name(n).ok()) else {
                continue;
            };
            if name == library.default_voice {
                continue;
            }
            match Reference::load(&entry.path()) {
                Ok(reference) => {
                    Self::add_variants(&mut library.presets, &name, &entry.path());
                    library.presets.insert(name, reference);
                }
                Err(err) => eprintln!("Skipping invalid voice {name}: {err}"),
            }
        }
        Ok(library)
    }

    fn add_variants(presets: &mut BTreeMap<String, Reference>, name: &str, dir: &Path) {
        let variants = dir.join("emotions");
        if !variants.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return;
        }
        for label in EMOTIONS {
            let path = variants.join(label);
            if !path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                continue;
            }
            match Reference::load(&path) {
                Ok(reference) => {
                    // ':' is never valid in public voice names.
                    presets.insert(format!("{name}:{label}"), reference);
                }
                Err(err) => eprintln!("Skipping invalid {label} reference for {name}: {err}"),
            }
        }
    }

    pub fn preset<'a>(&'a self, speech: &'a Speech) -> Option<&'a str> {
        let requested = speech.voice.as_deref();
        if let Some(label) = speech.reference_emotion() {
            let key = format!("{}:{label}", requested.unwrap_or(&self.default_voice));
            if let Some((preset, _)) = self.presets.get_key_value(&key) {
                return Some(preset);
            }
        }
        requested
    }

    pub fn list(&self) -> VoiceList {
        VoiceList {
            default_voice: self.default_voice.clone(),
            voices: self
                .presets
                .keys()
                .filter(|key| !key.contains(':'))
                .cloned()
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::symlink;

    fn add(root: &Path, name: &str) -> Result<PathBuf> {
        let dir = root.join(name);
        fs::create_dir(&dir)?;
        let clip = audio::Clip {
            pcm: vec![4; 2 * audio::RATE as usize],
            ..Default::default()
        };
        clip.save(&dir.join("reference.wav"))?;
        fs::write(
            dir.join("reference.txt"),
            format!("Private {name} transcript.\n"),
        )?;
        Ok(dir)
    }

    #[test]
    fn only_complete_named_references_are_published() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let default = add(root, "test")?;
        let extra = add(root, "assistant-2")?;
        add(root, ".backup")?;
        let broken = add(root, "bad")?;
        fs::write(broken.join("reference.txt"), " ")?;
        fs::create_dir(root.join("unfinished"))?;
        symlink(&default, root.join("linked"))?;
        let indirect = root.join("indirect");
        fs::create_dir(&indirect)?;
        for name in ["reference.wav", "reference.txt"] {
            symlink(default.join(name), indirect.join(name))?;
        }
        let library = Library::load(&default, root)?;
        assert_eq!(
            json!(library.list()),
            json!({
                "voices":["assistant-2","test"], "default_voice":"test"
            })
        );
        assert_eq!(
            json!(library.presets["assistant-2"]),
            json!({
                "voice_ref":extra.join("reference.wav"),
                "reference_text":"Private assistant-2 transcript."
            })
        );
        assert!(Library::load(&broken, root).is_err());
        Ok(())
    }

    #[test]
    fn custom_default_does_not_expose_unrelated_sibling_directories() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let default = add(tmp.path(), "old profile")?;
        add(tmp.path(), "private")?;
        let library = Library::load(&default, &tmp.path().join("voices"))?;
        assert_eq!(
            json!(library.list()),
            json!({"voices":["default"],"default_voice":"default"})
        );
        Ok(())
    }

    #[test]
    fn emotion_presets_are_private_and_fall_back_to_the_requested_voice() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let default = add(root, "test")?;
        let extra = add(root, "other")?;
        let variants = default.join("emotions");
        fs::create_dir(&variants)?;
        for label in EMOTIONS {
            add(&variants, label)?;
        }
        let others = extra.join("emotions");
        fs::create_dir(&others)?;
        add(&others, "sad")?;
        symlink(variants.join("angry"), others.join("angry"))?;
        fs::create_dir(others.join("happy"))?;
        let legacy = add(root, "legacy")?;
        symlink(&variants, legacy.join("emotions"))?;
        let library = Library::load(&default, root)?;
        assert_eq!(library.list().voices, ["legacy", "other", "test"]);
        assert_eq!(library.presets.len(), 3 + EMOTIONS.len() + 1);
        for (emotion, label) in [
            ("elation", "happy"),
            ("amusement", "happy"),
            ("enthusiasm", "happy"),
            ("sadness", "sad"),
            ("anger", "angry"),
            ("surprise", "surprised"),
            ("fear", "fearful"),
            ("disgust", "disgusted"),
        ] {
            let request: Speech = serde_json::from_value(json!({"text":"Hi", "emotion":emotion}))?;
            assert_eq!(library.preset(&request).unwrap(), format!("test:{label}"));
            assert_eq!(
                request.prompt("Hi", true),
                format!("<|emotion:{emotion}|>Hi")
            );
        }
        for (voice, emotion, expected) in [
            ("other", "anger", "other"),
            ("other", "elation", "other"),
            ("other", "sadness", "other:sad"),
            ("legacy", "anger", "legacy"),
            ("test", "relief", "test"),
        ] {
            let request: Speech =
                serde_json::from_value(json!({"text":"Hi","voice":voice,"emotion":emotion}))?;
            assert_eq!(library.preset(&request), Some(expected));
        }
        let plain: Speech = serde_json::from_value(json!({"text":"Hi"}))?;
        assert_eq!(library.preset(&plain), None);
        assert!(
            serde_json::from_value::<Speech>(json!({"text":"Hi","voice":"test:happy"})).is_err()
        );
        Ok(())
    }
}
