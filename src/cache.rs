//! Only fixed, safe English diagnostics are synthesized. The player never sees
//! any part of a detail until we know its complete duration.
use crate::{
    Config, Worker,
    audio::{self, Clip},
    private_dir,
    queue::Failure,
    xdg,
};
use anyhow::{Result, ensure};
use hound::{SampleFormat, WavReader};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub const INTRO: &str = "I cannot recognize the text";
const TOO_LONG: &str = "the error is too big to read, but is logged";
pub const MAX_FRAMES: usize = 10 * audio::RATE as usize;
const DETAILS: [(Failure, &str); 5] = [
    (Failure::MalformedJson, "malformed-json"),
    (Failure::InvalidRequest, "invalid-request"),
    (Failure::UnknownVoice, "unknown-voice"),
    (Failure::InvalidText, "invalid-text"),
    (Failure::SynthesisFailed, "engine-unavailable"),
];

pub struct Cache {
    intro: Vec<u8>,
    details: Vec<(Failure, Vec<u8>)>,
}

fn identity(model: &Path, wav: Option<&Path>, transcript: &str) -> Result<String> {
    // Include inode and change time so replacing the multi-GB GGUF in place
    // invalidates the cache without reading the entire model twice at startup.
    let meta = fs::metadata(model)?;
    let mut hash = Sha256::new();
    hash.update(b"kirika-24k-pcm16-v1");
    hash.update(model.as_os_str().as_encoded_bytes());
    for n in [
        meta.dev(),
        meta.ino(),
        meta.size(),
        meta.ctime() as u64,
        meta.ctime_nsec() as u64,
    ] {
        hash.update(n.to_le_bytes());
    }
    if let Some(wav) = wav {
        // Preserve the existing Higgs cache identity.
        hash.update(Sha256::digest(fs::read(wav)?));
    } else {
        hash.update(b"kokoro-preset-v1");
    }
    hash.update(Sha256::digest(transcript));
    for text in [INTRO, TOO_LONG]
        .into_iter()
        .chain(DETAILS.iter().map(|(f, _)| f.detail()))
    {
        hash.update(Sha256::digest(text));
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn directory(cfg: &Config) -> Result<PathBuf> {
    let id = match cfg.model_family {
        crate::Family::Kokoro => identity(&cfg.model, None, &cfg.kokoro_voice)?,
        crate::Family::Qwen if let Some(speaker) = &cfg.qwen_speaker => {
            identity(&cfg.model, None, speaker)?
        }
        crate::Family::Higgs | crate::Family::Qwen => {
            let reference = crate::voices::Reference::load(&cfg.voice_dir)?;
            identity(
                &cfg.model,
                Some(&reference.voice_ref),
                &reference.reference_text,
            )?
        }
    };
    Ok(xdg("XDG_CACHE_HOME", ".cache")?.join("errors").join(id))
}

fn load(path: &Path) -> Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file() && meta.len() <= (MAX_FRAMES * 2 + 4096) as u64,
        "invalid cached file"
    );
    let mut wav = WavReader::open(path)?;
    let spec = wav.spec();
    ensure!(
        spec.channels == 1
            && spec.sample_rate == audio::RATE
            && spec.bits_per_sample == 16
            && spec.sample_format == SampleFormat::Int
            && wav.duration() as usize <= MAX_FRAMES,
        "invalid cached speech format"
    );
    let frames = wav.duration() as usize;
    let mut pcm = Vec::with_capacity(frames * 2);
    for value in wav.samples::<i16>() {
        pcm.extend_from_slice(&value?.to_le_bytes());
    }
    ensure!(
        pcm.len() == frames * 2 && audio::onset(&pcm).is_some(),
        "invalid cached speech"
    );
    Ok(pcm)
}

fn store(dir: &Path, name: &str, pcm: Vec<u8>) -> Result<Vec<u8>> {
    let stage = tempfile::tempdir_in(dir)?;
    let path = stage.path().join(name);
    let clip = Clip {
        pcm,
        ..Clip::default()
    };
    clip.save(&path)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    let verified = load(&path)?;
    let dest = dir.join(name);
    let new = dest.symlink_metadata().is_err();
    fs::rename(path, &dest)?;
    crate::setup::written(&dest, crate::setup::Kind::Cache, new);
    Ok(verified)
}

async fn fixed(worker: &Worker, dir: &Path, name: &str, text: &str) -> Result<Vec<u8>> {
    if let Ok(pcm) = load(&dir.join(name)) {
        return Ok(pcm);
    }
    let clip = worker
        .synthesize(text, worker.diagnostic_voice(), Some("en"), 42, |_| Ok(()))
        .await?;
    store(dir, name, clip.pcm)
}

fn select_detail(clip: Option<Clip>, too_long: &[u8]) -> Vec<u8> {
    match clip {
        Some(clip) if clip.pcm.len() <= 2 * MAX_FRAMES => clip.pcm,
        _ => too_long.to_owned(),
    }
}

impl Cache {
    pub fn sample(&self) -> &[u8] {
        &self.intro
    }

    pub fn complete(cfg: &Config) -> Result<bool> {
        let dir = directory(cfg)?;
        Ok(["intro.wav", "too-long.wav"]
            .into_iter()
            .all(|name| load(&dir.join(name)).is_ok())
            && DETAILS
                .iter()
                .all(|(_, name)| load(&dir.join(format!("{name}.wav"))).is_ok()))
    }

    pub async fn prepare(cfg: &Config, worker: &Worker) -> Result<Self> {
        let dir = directory(cfg)?;
        private_dir(&dir)?;
        let intro = fixed(worker, &dir, "intro.wav", INTRO).await?;
        let too_long = fixed(worker, &dir, "too-long.wav", TOO_LONG).await?;
        let mut details = Vec::new();
        for (failure, label) in DETAILS {
            let name = format!("{label}.wav");
            let pcm = match load(&dir.join(&name)) {
                Ok(pcm) => pcm,
                Err(_) => {
                    let clip = worker.detail(failure.detail(), MAX_FRAMES).await?;
                    store(&dir, &name, select_detail(clip, &too_long))?
                }
            };
            details.push((failure, pcm));
        }
        eprintln!("Spoken errors ready in {}", dir.display());
        Ok(Self { intro, details })
    }

    pub fn announcement(&self, failure: Failure) -> Vec<u8> {
        let failure = if matches!(
            failure,
            Failure::UnsupportedControl
                | Failure::UnsupportedLanguage
                | Failure::MissingUnidic
                | Failure::MissingMecab
        ) {
            Failure::InvalidRequest
        } else {
            failure
        };
        let mut audio = self.intro.clone();
        audio.resize(audio.len() + 150 * audio::BYTES_PER_MS, 0);
        if let Some((_, pcm)) = self.details.iter().find(|(kind, _)| *kind == failure) {
            audio.extend_from_slice(pcm);
        }
        audio
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_regeneration_never_replaces_a_valid_prompt() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let path = dir.join("intro.wav");
        let valid = vec![4; audio::BYTES_PER_MS * 100];
        store(dir, "intro.wav", valid.clone())?;
        for invalid in [vec![0; valid.len()], vec![4; 2 * (MAX_FRAMES + 1)]] {
            assert!(store(dir, "intro.wav", invalid).is_err());
            assert_eq!(load(&path)?, valid);
            assert_eq!(fs::read_dir(dir)?.count(), 1);
        }
        fs::File::options().write(true).open(&path)?.set_len(128)?;
        assert!(load(&path).is_err());
        store(dir, "intro.wav", valid.clone())?;
        assert_eq!(load(&path)?, valid);
        Ok(())
    }

    #[test]
    fn exact_limit_and_order_never_leak_a_long_prefix() {
        for frames in [239_999, 240_000, 240_001] {
            let clip = Clip {
                pcm: vec![9; 2 * frames],
                ..Clip::default()
            };
            let selected = select_detail(Some(clip), &[3, 4]);
            let cache = Cache {
                intro: vec![1, 2],
                details: vec![(Failure::InvalidText, selected)],
            };
            let announcement = cache.announcement(Failure::InvalidText);
            assert_eq!(&announcement[..2], &[1, 2]);
            let detail = &announcement[2 + 150 * audio::BYTES_PER_MS..];
            if frames <= MAX_FRAMES {
                assert_eq!(detail, vec![9; 2 * frames]);
            } else {
                assert_eq!(detail, [3, 4]);
                assert!(!announcement.contains(&9));
            }
        }
        assert_eq!(select_detail(None, &[3, 4]), [3, 4]);
    }

    #[test]
    fn invalidates_when_model_voice_or_script_changes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let model = dir.path().join("model");
        let wav = dir.path().join("voice");
        fs::write(&model, "weights")?;
        fs::write(&wav, "a")?;
        let a = identity(&model, Some(&wav), "one")?;
        let preset = identity(&model, None, "af_heart")?;
        assert_ne!(preset, a);
        assert_ne!(preset, identity(&model, None, "af_bella")?);
        let copy = dir.path().join("copy");
        fs::copy(&wav, &copy)?;
        assert_eq!(a, identity(&model, Some(&copy), "one")?);
        assert_ne!(a, identity(&model, Some(&wav), "two")?);
        fs::write(&wav, "b")?;
        let b = identity(&model, Some(&wav), "one")?;
        assert_ne!(a, b);
        fs::write(&model, "new weights")?;
        assert_ne!(b, identity(&model, Some(&wav), "one")?);
        Ok(())
    }
}
