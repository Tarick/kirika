use anyhow::{Context, Result, ensure};
use hound::{SampleFormat, WavReader, WavSpec, WavWriter};
use std::{fs::File, io::BufWriter, path::Path};

pub const RATE: u32 = 24_000;
pub const BYTES_PER_MS: usize = RATE as usize * 2 / 1000;
pub const PREBUFFER_MS: usize = 120;
pub const THRESHOLD: u16 = 328; // -40 dBFS, absolute PCM16 peak.
pub const MAX_MS: usize = 60_000;

pub fn onset(bytes: &[u8]) -> Option<usize> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .position(|pair| i16::from_le_bytes(*pair).unsigned_abs() >= THRESHOLD)
}

#[derive(Default)]
pub struct Clip {
    pub pcm: Vec<u8>,
    pub first_ms: f64,
    pub generation_ms: f64,
    // (time at decoded chunk arrival, cumulative audio bytes)
    pub arrivals: Vec<(f64, usize)>,
}

impl Clip {
    pub fn push(&mut self, bytes: &[u8], elapsed_ms: f64) -> Result<()> {
        ensure!(
            !bytes.is_empty() && bytes.len().is_multiple_of(2),
            "invalid PCM16 chunk"
        );
        ensure!(
            self.pcm.len() + bytes.len() <= MAX_MS * BYTES_PER_MS,
            crate::engine::Fault("generation_limit")
        );
        if self.arrivals.is_empty() {
            self.first_ms = elapsed_ms;
        }
        self.pcm.extend(bytes);
        self.arrivals.push((elapsed_ms, self.pcm.len()));
        Ok(())
    }

    pub fn seconds(&self) -> f64 {
        self.pcm.len() as f64 / (2 * RATE) as f64
    }

    /// Simulate a fixed-rate consumer starting at the prebuffer threshold.
    /// A late chunk delays playback once, shifting all subsequent deadlines.
    pub fn stalls(&self) -> (usize, f64) {
        let mut deadline = None;
        let (mut count, mut total) = (0, 0.0);
        let mut previous = 0;
        for &(at, bytes) in &self.arrivals {
            if let Some(end) = deadline {
                if at > end {
                    total += at - end;
                    count += 1;
                }
                deadline = Some(at.max(end) + (bytes - previous) as f64 / BYTES_PER_MS as f64);
            } else if bytes >= PREBUFFER_MS * BYTES_PER_MS {
                deadline = Some(at + bytes as f64 / BYTES_PER_MS as f64);
            }
            previous = bytes;
        }
        (count, total)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let spec = WavSpec {
            channels: 1,
            sample_rate: RATE,
            bits_per_sample: 16,
            sample_format: SampleFormat::Int,
        };
        let file =
            File::create_new(path).with_context(|| format!("create new {}", path.display()))?;
        let mut writer = WavWriter::new(BufWriter::new(file), spec)?;
        for pair in self.pcm.as_chunks::<2>().0 {
            writer.write_sample(i16::from_le_bytes(*pair))?;
        }
        writer.finalize()?;
        Ok(())
    }
}

pub fn validate_reference(path: &Path) -> Result<()> {
    let mut wav = WavReader::open(path).with_context(|| format!("open {}", path.display()))?;
    let spec = wav.spec();
    ensure!(
        spec.sample_format == SampleFormat::Int
            && spec.sample_rate == RATE
            && spec.channels == 1
            && spec.bits_per_sample == 16,
        "expected 24 kHz mono PCM16 WAV"
    );
    ensure!(
        (RATE..=RATE * 60).contains(&wav.duration()),
        "reference must be 1–60 seconds"
    );
    let mut peak = 0;
    for sample in wav.samples::<i16>() {
        peak = peak.max(sample?.unsigned_abs());
    }
    ensure!(peak >= THRESHOLD, "silent reference");
    Ok(())
}

/// Linear gain for both destinations. Preserve the original PCM for signal checks.
pub fn adjust(bytes: &[u8], volume: Option<u16>) -> std::borrow::Cow<'_, [u8]> {
    let gain = volume.unwrap_or(100);
    if gain == 100 {
        return bytes.into();
    }
    let mut result = bytes.to_vec();
    for sample in result.as_chunks_mut::<2>().0 {
        let scaled = i32::from(i16::from_le_bytes(*sample)) * i32::from(gain) / 100;
        *sample = (scaled.clamp(i16::MIN.into(), i16::MAX.into()) as i16).to_le_bytes();
    }
    result.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gain_clamps_both_polarities_without_changing_the_input() {
        let pcm = [20_000_i16, -20_000, 500].map(i16::to_le_bytes).concat();
        let loud = [i16::MAX, i16::MIN, 1000].map(i16::to_le_bytes).concat();
        assert_eq!(adjust(&pcm, Some(200)).as_ref(), loud);
        assert_eq!(adjust(&pcm, Some(0)).as_ref(), [0; 6]);
        assert_eq!(adjust(&pcm, None).as_ref(), pcm);
        assert!(matches!(
            adjust(&pcm, Some(100)),
            std::borrow::Cow::Borrowed(_)
        ));
    }

    #[test]
    fn wav_and_onset() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("reference.wav");
        let mut c = Clip::default();
        c.push(&vec![0; 2 * RATE as usize], 2.)?;
        c.save(&path)?;
        assert!(validate_reference(&path).is_err());
        c.push(&i16::MIN.to_le_bytes(), 3.)?;
        assert_eq!(onset(&c.pcm), Some(RATE as usize));
        assert!(c.save(&path).is_err());
        let path = dir.path().join("speech.wav");
        c.save(&path)?;
        validate_reference(&path)?;
        assert!(c.push(&[1], 4.).is_err());
        Ok(())
    }

    #[test]
    fn estimates_only_gaps_after_buffer() -> Result<()> {
        let mut c = Clip::default();
        for time in [1., 200., 300., 430., 450.] {
            c.push(&[0; 60 * BYTES_PER_MS], time)?;
        }
        assert_eq!(c.stalls(), (1, 50.));
        Ok(())
    }
}
