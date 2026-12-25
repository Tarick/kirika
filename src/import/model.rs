//! CPU inference for Silero VAD and the sherpa-onnx SenseVoiceSmall export.
//! Only offline voice preparation and verification load the shared runtime.
use crate::{audio::RATE, validate_text, voices::EMOTIONS};
use anyhow::{Context, Result, ensure};
use kaldi_fbank::{FbankOptions, WindowType, compute_fbank};
use ort::{environment::Environment, session::Session, value::TensorRef};
use std::{fs, path::Path, ptr};

pub const RUNTIME: &str = "onnxruntime/lib/libonnxruntime.so";
const BINS: usize = 80;
const SAMPLE_RATE: i64 = 16_000;
const SAMPLES: usize = 512;
const CONTEXT: usize = 64;

pub fn load(tools: &Path, language: &str) -> Result<(Session, SenseVoice)> {
    let env = ort::init_from(tools.join(RUNTIME).canonicalize()?)
        .context("load ONNX Runtime for voice import")?
        .with_telemetry(false)
        .build()?;
    let vad = session(&env, &tools.join(&crate::catalog::BUILTIN.import["vad"]), 1)?;
    let model = session(
        &env,
        &tools.join(&crate::catalog::BUILTIN.import["recognizer"]),
        4,
    )?;
    Ok((vad, SenseVoice::new(model, tools, language)?))
}

fn session(env: &Environment, path: &Path, threads: usize) -> Result<Session> {
    Session::builder(env)?
        .with_intra_threads(threads)
        .map_err(ort::Error::<()>::from)?
        .with_inter_threads(1)
        .map_err(ort::Error::<()>::from)?
        .commit_from_file(path)
        .with_context(|| format!("load {}", path.display()))
}

// Keep the original 24 kHz reference intact. Both networks take 16 kHz,
// but Silero expects normalized samples and SenseVoice expects PCM16 units.
fn resample(input: &[f32]) -> Result<Vec<f32>> {
    let expected = (input.len() * 2 + 1) / 3;
    let mut samples = vec![0f32; expected + 1];
    let mut written = 0;
    // SAFETY: soxr's default I/O is mono interleaved f32 here. Buffers are
    // disjoint, sized in samples and live for the entire synchronous call.
    // A null input count tells soxr to consume all input and flush the tail.
    let error = unsafe {
        let quality = soxr_sys::soxr_quality_spec(soxr_sys::SOXR_20_BITQ.into(), 0);
        soxr_sys::soxr_oneshot(
            RATE.into(),
            SAMPLE_RATE as f64,
            1,
            input.as_ptr().cast(),
            input.len(),
            ptr::null_mut(),
            samples.as_mut_ptr().cast(),
            samples.len(),
            &mut written,
            ptr::null(),
            &quality,
            ptr::null(),
        )
    };
    ensure!(
        error.is_null() && written == expected,
        "failed to resample speech to 16 kHz"
    );
    samples.truncate(written);
    Ok(samples)
}

/// Silero's recurrent state and left context belong to exactly one recording.
pub struct Detector {
    state: [f32; 256],
    window: [f32; CONTEXT + SAMPLES],
}

impl Detector {
    pub fn new() -> Self {
        Self {
            state: [0.; 256],
            window: [0.; CONTEXT + SAMPLES],
        }
    }

    pub fn probabilities(&mut self, vad: &mut Session, pcm: &[i16]) -> Result<Vec<f32>> {
        let mut input: Vec<_> = pcm.iter().map(|&s| f32::from(s) / 32768.).collect();
        // Only pad inference. The last published reference may end mid-frame.
        input.resize(pcm.len().next_multiple_of(super::FRAME), 0.);
        let audio = resample(&input)?;
        let mut probs = Vec::with_capacity(audio.len() / SAMPLES);
        let rate = [SAMPLE_RATE];
        for chunk in audio.as_chunks::<SAMPLES>().0 {
            self.window[CONTEXT..].copy_from_slice(chunk);
            let outputs = vad.run(ort::inputs![
                "input" => TensorRef::from_array_view(([1, self.window.len()], &self.window[..]))?,
                "state" => TensorRef::from_array_view(([2, 1, 128], &self.state[..]))?,
                "sr" => TensorRef::from_array_view(([] as [usize; 0], &rate[..]))?,
            ])?;
            ensure!(outputs.len() == 2, "unexpected Silero output count");
            let (_, prob) = outputs[0].try_extract_tensor::<f32>()?;
            let (_, state) = outputs[1].try_extract_tensor::<f32>()?;
            ensure!(
                prob.len() == 1 && (0.0..=1.).contains(&prob[0]) && state.len() == self.state.len(),
                "invalid Silero prediction"
            );
            probs.push(prob[0]);
            self.state.copy_from_slice(state);
            self.window[..CONTEXT].copy_from_slice(&chunk[SAMPLES - CONTEXT..]);
        }
        Ok(probs)
    }
}

pub struct SenseVoice {
    model: Session,
    width: usize,
    shift: usize,
    offset: Vec<f32>,
    scale: Vec<f32>,
    language: [i32; 1],
    itn: [i32; 1],
    decoder: Decoder,
}

impl SenseVoice {
    fn new(model: Session, tools: &Path, language: &str) -> Result<Self> {
        let meta = model.metadata()?;
        let get = |key: &str| {
            meta.custom(key)
                .with_context(|| format!("missing SenseVoice metadata: {key}"))
        };
        let values = |key| -> Result<Vec<f32>> {
            get(key)?
                .split(',')
                .map(|v| v.trim().parse().context("invalid normalization parameter"))
                .collect()
        };
        let width: usize = get("lfr_window_size")?.parse()?;
        let shift: usize = get("lfr_window_shift")?.parse()?;
        let offset = values("neg_mean")?;
        let scale = values("inv_stddev")?;
        ensure!(
            width > 0
                && shift > 0
                && width.checked_mul(BINS) == Some(offset.len())
                && offset.len() == scale.len(),
            "invalid SenseVoice feature dimensions"
        );
        let language = [get(&format!("lang_{language}"))?.parse()?];
        let itn = [get("with_itn")?.parse()?];
        let decoder = Decoder::load(&tools.join(&crate::catalog::BUILTIN.import["tokens"]))?;
        drop(meta);
        Ok(Self {
            model,
            width,
            shift,
            offset,
            scale,
            language,
            itn,
            decoder,
        })
    }

    pub fn analyze(&mut self, pcm: &[i16]) -> Result<Option<Prediction>> {
        let samples = resample(&pcm.iter().map(|&s| f32::from(s)).collect::<Vec<_>>())?;
        let mut opts = FbankOptions::default();
        opts.frame_opts.dither = 0.;
        opts.frame_opts.window_type = WindowType::Hamming;
        opts.frame_opts.snip_edges = false;
        opts.mel_opts.num_bins = BINS as i32;
        let banks = compute_fbank(&opts, &samples);

        // Stack consecutive filter banks and apply the export's normalization.
        let windows = banks.windows(self.width).step_by(self.shift);
        let frames = windows.len();
        ensure!(frames > 0, "too few frames for SenseVoice");
        let mut x = Vec::with_capacity(frames * self.offset.len());
        for window in windows {
            for (i, value) in window.iter().flatten().enumerate() {
                x.push((value + self.offset[i]) * self.scale[i]);
            }
        }
        let length = [i32::try_from(frames)?];
        let outputs = self.model.run(ort::inputs![
            "x" => TensorRef::from_array_view(([1, frames, self.offset.len()], x.as_slice()))?,
            "x_length" => TensorRef::from_array_view(([1], &length[..]))?,
            "language" => TensorRef::from_array_view(([1], &self.language[..]))?,
            "text_norm" => TensorRef::from_array_view(([1], &self.itn[..]))?,
        ])?;
        ensure!(outputs.len() > 0, "no SenseVoice predictions");
        let (shape, logits) = outputs[0].try_extract_tensor::<f32>()?;
        ensure!(
            shape.len() == 3 && shape[0] == 1 && shape[2] == self.decoder.tokens.len() as i64,
            "SenseVoice vocabulary does not match the model"
        );
        self.decoder.decode(logits)
    }
}

#[derive(Debug)]
pub struct Prediction {
    pub text: String,
    pub language: String,
    pub emotion: String,
    pub emotion_score: f64,
    pub unknown_score: f64,
    pub text_score: f64,
}

struct Decoder {
    tokens: Vec<String>,
    unknown: usize,
}

// Use the first maximum, matching the model's greedy CTC decoder on ties.
fn winner(row: &[f32]) -> usize {
    (1..row.len()).fold(0, |best, i| if row[i] > row[best] { i } else { best })
}

fn confidence(row: &[f32], best: usize) -> f64 {
    1. / row
        .iter()
        .map(|v| f64::from((v - row[best]).exp()))
        .sum::<f64>()
}

impl Decoder {
    fn load(path: &Path) -> Result<Self> {
        let mut tokens = Vec::new();
        for line in fs::read_to_string(path)?.lines() {
            let (token, id) = line.rsplit_once(' ').context("invalid SenseVoice token")?;
            ensure!(
                id.parse::<usize>()? == tokens.len(),
                "unexpected SenseVoice token index"
            );
            tokens.push(token.to_owned());
        }
        let unknown = tokens
            .iter()
            .position(|t| t == "<|EMO_UNKNOWN|>")
            .context("missing unknown emotion token")?;
        Ok(Self { tokens, unknown })
    }

    fn decode(&self, logits: &[f32]) -> Result<Option<Prediction>> {
        let mut rows = logits.chunks_exact(self.tokens.len());
        ensure!(
            rows.remainder().is_empty() && rows.len() >= 4,
            "missing SenseVoice prompt positions"
        );
        let label = |index: usize| {
            self.tokens[index]
                .trim_matches(['<', '|', '>'])
                .to_ascii_lowercase()
        };
        let language = label(winner(rows.next().unwrap()));
        let mut scores = rows.next().unwrap().to_vec();
        let event = label(winner(rows.next().unwrap()));
        let mut previous = winner(rows.next().unwrap()); // inverse text normalization
        if language == "nospeech" || event != "speech" {
            return Ok(None);
        }
        // Measure ambiguity before masking the unknown label to rank emotions.
        let top = winner(&scores);
        let unknown_score =
            f64::from((scores[self.unknown] - scores[top]).exp()) * confidence(&scores, top);
        scores[self.unknown] = f32::NEG_INFINITY;
        let best = winner(&scores);
        let emotion_score = confidence(&scores, best);
        let mut emotion = label(best);
        if (emotion != "neutral" && !EMOTIONS.contains(&emotion.as_str()))
            || unknown_score > 0.95
            || emotion_score < 0.55
        {
            emotion = "unknown".into();
        }

        // Collapse repeated tokens before removing blanks. Two tokens separated
        // by a blank still represent two occurrences of the same word.
        let mut text = String::new();
        let mut sum = 0.;
        let mut count = 0;
        for row in rows {
            let id = winner(row);
            if id != 0 && id != previous {
                text.push_str(&self.tokens[id]);
                sum += confidence(row, id);
                count += 1;
            }
            previous = id;
        }
        let text = text.replace('▁', " ").trim().to_owned();
        if !text.chars().any(char::is_alphanumeric) || validate_text(&text).is_err() {
            return Ok(None);
        }
        Ok(Some(Prediction {
            text,
            language,
            emotion,
            emotion_score,
            unknown_score,
            text_score: sum / f64::from(count),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctc_repeats_ambiguous_emotions_and_model_tags() -> Result<()> {
        let tokens = [
            "<unk>",
            "<|en|>",
            "<|SAD|>",
            "<|Speech|>",
            "<|withitn|>",
            "▁hello",
            "<|EMO_UNKNOWN|>",
            "<|HAPPY|>",
            "<|BGM|>",
        ];
        let decoder = Decoder {
            tokens: tokens.map(str::to_owned).into(),
            unknown: 6,
        };
        let mut logits = [1, 2, 3, 4, 5, 5, 0, 5].map(|id| {
            let mut row = [0.; 9];
            row[id] = 10.;
            row
        });
        let speech = decoder.decode(logits.as_flattened())?.unwrap();
        assert_eq!(speech.text, "hello hello");
        assert_eq!(speech.language, "en");
        assert_eq!(speech.emotion, "sad");
        logits[1][7] = 10.;
        assert_eq!(
            decoder.decode(logits.as_flattened())?.unwrap().emotion,
            "unknown"
        );
        logits[1][7] = 0.;
        logits[1][6] = 20.;
        assert_eq!(
            decoder.decode(logits.as_flattened())?.unwrap().emotion,
            "unknown"
        );
        logits[7][8] = 20.;
        assert!(decoder.decode(logits.as_flattened())?.is_none());
        logits[7][8] = 0.;
        logits[2][8] = 20.;
        assert!(decoder.decode(logits.as_flattened())?.is_none());
        assert!(decoder.decode(&[0.; 9]).is_err());
        Ok(())
    }

    #[test]
    fn resampling_preserves_frame_counts_and_pcm_units() -> Result<()> {
        for frames in [1, 256] {
            let audio = resample(&vec![2000.; frames * super::super::FRAME])?;
            assert_eq!(audio.len(), frames * SAMPLES);
            assert!((audio[audio.len() / 2] - 2000.).abs() < 1.);
        }
        Ok(())
    }
}
