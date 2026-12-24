//! Qwen3-TTS 0.6B's single-file BF16 layout. Read the small speaker encoder
//! once and stream the frozen talker into a new CustomVoice checkpoint.
use anyhow::{Context, Result, ensure};
use ndarray::{Array1, Array2};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
};

pub const SLOT: usize = 3000;
const TABLE: &str = "talker.model.codec_embedding.weight";

#[derive(Deserialize, Serialize)]
struct Tensor {
    dtype: String,
    shape: Vec<usize>,
    data_offsets: [usize; 2],
}

pub struct Weights {
    file: File,
    start: u64,
    header: BTreeMap<String, Tensor>,
    encoder: Vec<u8>,
}

impl Weights {
    pub fn open(path: &Path) -> Result<Self> {
        let mut file = File::open(path)?;
        let mut size = [0; 8];
        file.read_exact(&mut size)?;
        let size = usize::try_from(u64::from_le_bytes(size))?;
        ensure!(size <= 1 << 20, "oversized Qwen tensor header");
        let mut data = vec![0; size];
        file.read_exact(&mut data)?;
        let header: BTreeMap<String, Tensor> = serde_json::from_slice(&data)?;
        let start = file.stream_position()?;
        let mut sorted: Vec<_> = header.iter().collect();
        sorted.sort_unstable_by_key(|(_, t)| t.data_offsets[0]);
        let mut end = 0usize;
        let mut encoder_end = 0;
        for (name, t) in sorted {
            let bytes = t
                .shape
                .iter()
                .try_fold(2usize, |n, &s| n.checked_mul(s))
                .context("invalid tensor shape")?;
            let begin = end;
            end = end.checked_add(bytes).context("invalid tensor size")?;
            ensure!(
                t.dtype == "BF16" && bytes > 0 && t.data_offsets == [begin, end],
                "expected contiguous BF16 tensors in Base snapshot"
            );
            if name.starts_with("speaker_encoder.") {
                ensure!(
                    begin == encoder_end && end <= 32 << 20,
                    "unsupported Qwen encoder layout"
                );
                encoder_end = end;
            } else {
                ensure!(name.starts_with("talker."), "unexpected Qwen tensor");
            }
        }
        ensure!(
            start.checked_add(end as u64) == Some(file.metadata()?.len())
                && header.get(TABLE).is_some_and(|t| t.shape == [3072, 1024]),
            "invalid Qwen3-TTS 0.6B weights"
        );
        let mut encoder = vec![0; encoder_end];
        file.read_exact(&mut encoder)?;
        Ok(Self {
            file,
            start,
            header,
            encoder,
        })
    }

    // A successful process exit alone cannot distinguish an unchanged speaker
    // checkpoint from supervised learning. Check both transformer stacks on disk.
    pub fn verify_update(mut self, path: &Path) -> Result<()> {
        let mut updated = Self::open(path)?;
        ensure!(
            self.header.len() == updated.header.len()
                && self
                    .header
                    .iter()
                    .all(|(key, t)| updated.header.get(key).is_some_and(|u| u.shape == t.shape)),
            "trained model has different tensor names or dimensions"
        );
        for stack in ["talker.model", "talker.code_predictor.model"] {
            let key = format!("{stack}.layers.0.self_attn.q_proj.weight");
            ensure!(
                self.read_projection(&key)? != updated.read_projection(&key)?,
                "no saved weight change in {stack}. Check the learning rate and dataset"
            );
        }
        Ok(())
    }

    fn read_projection(&mut self, key: &str) -> Result<Vec<u8>> {
        let tensor = self
            .header
            .get(key)
            .with_context(|| format!("missing {key}"))?;
        ensure!(
            tensor.shape == [2048, 1024],
            "unexpected projection dimensions"
        );
        let [a, b] = tensor.data_offsets;
        self.file.seek(SeekFrom::Start(self.start + a as u64))?;
        let mut bytes = vec![0; b - a];
        self.file.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    fn tensor(&self, key: &str, shape: &[usize]) -> Result<Vec<f32>> {
        let name = format!("speaker_encoder.{key}");
        let t = self
            .header
            .get(&name)
            .with_context(|| format!("missing {name}"))?;
        ensure!(t.shape == shape, "wrong dimensions for {name}");
        let [a, b] = t.data_offsets;
        Ok(self.encoder[a..b]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&[lo, hi]| f32::from_le_bytes([0, 0, lo, hi]))
            .collect())
    }

    pub fn layer(
        &self,
        key: &str,
        input: usize,
        output: usize,
        kernel: usize,
    ) -> Result<(Array2<f32>, Array1<f32>)> {
        let w = self.tensor(&format!("{key}.weight"), &[output, input, kernel])?;
        let b = self.tensor(&format!("{key}.bias"), &[output])?;
        Ok((
            Array2::from_shape_vec((output, input * kernel), w)?,
            b.into(),
        ))
    }

    pub fn save(mut self, path: &Path, speaker: &Array1<f32>) -> Result<()> {
        ensure!(
            speaker.len() == 1024 && speaker.iter().all(|v| v.is_finite()),
            "invalid speaker vector"
        );
        self.header.retain(|name, _| name.starts_with("talker."));
        for t in self.header.values_mut() {
            t.data_offsets = t.data_offsets.map(|offset| offset - self.encoder.len());
        }
        let mut header = serde_json::to_vec(&self.header)?;
        header.resize(header.len().next_multiple_of(8), b' ');
        let mut file = File::create_new(path)?;
        file.write_all(&(header.len() as u64).to_le_bytes())?;
        file.write_all(&header)?;
        let start = file.stream_position()?;
        let source = self.start + self.encoder.len() as u64;
        self.file.seek(SeekFrom::Start(source))?;
        let expected = self.file.metadata()?.len() - source;
        ensure!(
            std::io::copy(&mut self.file, &mut file)? == expected,
            "incomplete talker weights"
        );
        let slot = self.header[TABLE].data_offsets[0] + SLOT * 1024 * 2;
        file.seek(SeekFrom::Start(start + slot as u64))?;
        let mut row = Vec::with_capacity(2048);
        for value in speaker {
            // Round FP32 to nearest BF16, ties to even.
            let bits = value.to_bits();
            let rounded = (bits + 0x7fff + ((bits >> 16) & 1)) >> 16;
            row.extend((rounded as u16).to_le_bytes());
        }
        file.write_all(&row)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkpoint_drops_encoder_and_only_changes_the_selected_row() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let input = tmp.path().join("base");
        let output = tmp.path().join("custom");
        let bytes = 3072 * 1024 * 2;
        let header = serde_json::json!({
            "speaker_encoder.test": {"dtype":"BF16","shape":[1],"data_offsets":[0,2]},
            (TABLE): {"dtype":"BF16","shape":[3072,1024],"data_offsets":[2,bytes+2]},
        });
        let header = serde_json::to_vec(&header)?;
        let mut base = File::create_new(&input)?;
        base.write_all(&(header.len() as u64).to_le_bytes())?;
        base.write_all(&header)?;
        base.write_all(&[0x80, 0x3f])?;
        assert!(Weights::open(&input).is_err());
        let start = base.stream_position()?;
        base.set_len(start + bytes as u64)?;
        let weights = Weights::open(&input)?;
        assert_eq!(weights.tensor("test", &[1])?, [1.]);
        weights.save(&output, &Array1::from_elem(1024, -1.5))?;
        let mut custom = Weights::open(&output)?;
        assert_eq!(custom.header.len(), 1);
        assert_eq!(custom.header[TABLE].data_offsets, [0, bytes]);
        let mut data = Vec::new();
        custom.file.read_to_end(&mut data)?;
        let offset = SLOT * 2048;
        assert!(data[..offset].iter().all(|v| *v == 0));
        assert_eq!(data[offset..offset + 2048], [0xc0, 0xbf].repeat(1024));
        assert!(data[offset + 2048..].iter().all(|v| *v == 0));
        Ok(())
    }
}
