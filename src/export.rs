//! Publish complete WAVs only, including when HTTP splits a sample across chunks.
use anyhow::{Context, Result, ensure};
use hound::{SampleFormat, WavSpec, WavWriter};
use std::{
    fs::File,
    io::BufWriter,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

pub struct Wav {
    writer: WavWriter<BufWriter<File>>,
    staging: NamedTempFile,
    path: PathBuf,
    odd: Option<u8>,
    bytes: u64,
}

impl Wav {
    pub fn new(path: &Path) -> Result<Self> {
        ensure!(
            !path.try_exists()?,
            "refusing to overwrite {}",
            path.display()
        );
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let staging = NamedTempFile::new_in(parent).context("create temporary WAV")?;
        let writer = WavWriter::new(
            BufWriter::new(staging.reopen()?),
            WavSpec {
                channels: 1,
                sample_rate: 24_000,
                bits_per_sample: 16,
                sample_format: SampleFormat::Int,
            },
        )?;
        Ok(Self {
            writer,
            staging,
            path: path.to_owned(),
            odd: None,
            bytes: 0,
        })
    }

    pub fn push(&mut self, mut chunk: &[u8]) -> Result<()> {
        if chunk.is_empty() {
            return Ok(());
        }
        self.bytes += chunk.len() as u64;
        ensure!(
            self.bytes <= u32::MAX as u64 - 36,
            "WAV exceeds the RIFF size limit"
        );
        if let Some(low) = self.odd.take() {
            self.writer
                .write_sample(i16::from_le_bytes([low, chunk[0]]))?;
            chunk = &chunk[1..];
        }
        let (pairs, tail) = chunk.as_chunks::<2>();
        for pair in pairs {
            self.writer.write_sample(i16::from_le_bytes(*pair))?;
        }
        self.odd = tail.first().copied();
        Ok(())
    }

    pub fn finish(self) -> Result<()> {
        ensure!(
            self.bytes > 0 && self.odd.is_none(),
            "empty or incomplete PCM16 stream"
        );
        self.writer.finalize()?;
        self.staging
            .persist_noclobber(&self.path)
            .context("save completed WAV")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn odd_chunks_and_cancelled_writes_never_publish_partial_wavs() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("sample.wav");
        let mut partial = Wav::new(&path)?;
        partial.push(&[12])?;
        assert!(partial.finish().is_err());
        assert!(!path.exists());
        let mut wav = Wav::new(&path)?;
        wav.push(&[1])?;
        wav.push(&[0, 255])?;
        wav.push(&[255])?;
        wav.finish()?;
        let samples = hound::WavReader::open(&path)?
            .into_samples::<i16>()
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(samples, [1, -1]);
        assert!(Wav::new(&path).is_err());
        Ok(())
    }
}
