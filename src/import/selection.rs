//! Bounded speech segmentation, candidate ranking and reference selection.
use super::{FRAME, model::Prediction};
use crate::audio::{RATE, THRESHOLD};
use anyhow::Result;
use serde::Serialize;
use std::{collections::VecDeque, path::Path};

const CONTEXT: usize = 5; // 160 ms
const MAX_FRAMES: usize = 625; // 20 s

struct Frame {
    pcm: Vec<i16>,
    voiced: bool,
}

#[derive(Default)]
pub struct Segments {
    frames: VecDeque<Frame>,
    index: usize,
    active: bool,
    quiet: usize,
}

pub struct Segment {
    start: usize,
    frames: Vec<Frame>,
}

impl Segments {
    pub fn push(&mut self, pcm: &[i16], probability: f32) -> Option<Segment> {
        let voiced = probability >= 0.5;
        self.frames.push_back(Frame {
            pcm: pcm.to_vec(),
            voiced,
        });
        self.index += 1;
        self.active |= voiced;
        if !self.active {
            self.keep_context();
            return None;
        }
        self.quiet = if probability < 0.35 {
            self.quiet + 1
        } else {
            0
        };
        // Accept a shorter pause once we have eight seconds of audio.
        let pause = if self.frames.len() >= 250 { 10 } else { 20 };
        if self.quiet >= pause || self.frames.len() >= MAX_FRAMES {
            return self.finish();
        }
        None
    }

    fn keep_context(&mut self) {
        self.frames
            .drain(..self.frames.len().saturating_sub(CONTEXT));
    }

    pub fn finish(&mut self) -> Option<Segment> {
        if !self.active {
            return None;
        }
        let start = self.index - self.frames.len();
        let end = self.frames.len() - self.quiet.saturating_sub(CONTEXT);
        let frames = self.frames.drain(..end).collect();
        self.keep_context();
        self.active = false;
        self.quiet = 0;
        Some(Segment { start, frames })
    }
}

#[derive(Serialize)]
pub struct Info {
    source: String,
    start_seconds: f64,
    seconds: f64,
    pub language: String,
    pub emotion: String,
    emotion_score: f64,
    unknown_score: f64,
    text_score: f64,
    speech_fraction: f64,
    clipped_fraction: f64,
    score: f64,
}

pub struct Candidate {
    pub pcm: Vec<i16>,
    pub text: String,
    pub info: Info,
}

impl Segment {
    pub fn candidate(
        self,
        path: &Path,
        predict: impl FnOnce(&[i16]) -> Result<Option<Prediction>>,
    ) -> Result<Option<Candidate>> {
        let voiced = self.frames.iter().filter(|frame| frame.voiced).count();
        if voiced < 16 {
            return Ok(None);
        }
        let speech_fraction = voiced as f64 / self.frames.len() as f64;
        let mut pcm: Vec<_> = self
            .frames
            .into_iter()
            .flat_map(|frame| frame.pcm)
            .collect();
        let peak = pcm.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0);
        if pcm.len() < RATE as usize || peak < THRESHOLD {
            return Ok(None);
        }
        let clipped = pcm.iter().filter(|s| s.unsigned_abs() >= 32_760).count();
        let clipped_fraction = clipped as f64 / pcm.len() as f64;
        if clipped_fraction > 0.01 {
            return Ok(None);
        }
        let Some(prediction) = predict(&pcm)? else {
            return Ok(None);
        };
        let seconds = pcm.len() as f64 / f64::from(RATE);
        let duration = 1f64.min(seconds / 8.).min(15. / seconds);
        let score = 0.35 * prediction.emotion_score * (1. - prediction.unknown_score)
            + 0.25 * prediction.text_score
            + 0.20 * duration
            + 0.20 * speech_fraction
            - 25. * clipped_fraction;

        // Cap gain to avoid amplifying hiss in quiet recordings.
        let gain = 4f32.min(26_000. / f32::from(peak));
        for sample in &mut pcm {
            *sample = (f32::from(*sample) * gain).round_ties_even() as i16;
        }
        Ok(Some(Candidate {
            pcm,
            text: prediction.text,
            info: Info {
                source: path.to_string_lossy().into_owned(),
                start_seconds: (self.start * FRAME) as f64 / f64::from(RATE),
                seconds,
                speech_fraction,
                clipped_fraction,
                score,
                language: prediction.language,
                emotion: prediction.emotion,
                emotion_score: prediction.emotion_score,
                unknown_score: prediction.unknown_score,
                text_score: prediction.text_score,
            },
        }))
    }
}

// At most eight winners. Preserve encounter order for equal scores.
#[derive(Default)]
pub struct Winners {
    pub clips: Vec<Candidate>,
    pub count: usize,
}

impl Winners {
    pub fn consider(&mut self, clip: Candidate) {
        self.count += 1;
        self.rank(clip);
    }

    fn rank(&mut self, clip: Candidate) {
        if let Some(old) = self
            .clips
            .iter_mut()
            .find(|c| c.info.emotion == clip.info.emotion)
        {
            if clip.info.score > old.info.score {
                *old = clip;
            }
        } else {
            self.clips.push(clip);
        }
    }

    pub fn merge(&mut self, file: Self) {
        self.count += file.count;
        for clip in file.clips {
            self.rank(clip);
        }
    }

    pub fn base(&self) -> Option<&Candidate> {
        self.clips
            .iter()
            .find(|c| c.info.emotion == "neutral")
            .or_else(|| {
                self.clips
                    .iter()
                    .reduce(|a, b| if b.info.score > a.info.score { b } else { a })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pauses_padding_and_continuous_speech_limit() {
        let mut input = Segments::default();
        let mut parts = Vec::new();
        for (count, prob) in [(30, 0.01), (50, 0.99), (40, 0.01), (700, 0.99)] {
            for _ in 0..count {
                if let Some(part) = input.push(&[], prob) {
                    parts.push((part.start, part.frames.len()));
                }
            }
        }
        let tail = input.finish().unwrap();
        parts.push((tail.start, tail.frames.len()));
        assert_eq!(parts, [(25, 60), (115, 625), (740, 80)]);
        assert!(input.finish().is_none());
    }

    fn clip(name: &str, label: &str, frames: usize, value: i16, unknown: f64) -> Option<Candidate> {
        let mut input = Segments::default();
        for _ in 0..frames {
            assert!(input.push(&[value; FRAME], 0.98).is_none());
        }
        input
            .finish()
            .unwrap()
            .candidate(Path::new(name), |_| {
                Ok(Some(Prediction {
                    text: "Test.".into(),
                    language: "en".into(),
                    emotion: label.into(),
                    emotion_score: 0.9,
                    unknown_score: unknown,
                    text_score: 0.95,
                }))
            })
            .unwrap()
    }

    #[test]
    fn rejects_bad_audio_and_keeps_first_winner_per_emotion() {
        assert!(clip("short", "happy", 25, 3000, 0.05).is_none());
        assert!(clip("silent", "happy", 250, 0, 0.05).is_none());
        assert!(clip("clipped", "happy", 250, 32767, 0.05).is_none());
        let mut best = Winners::default();
        for (name, frames, unknown) in [
            ("brief", 50, 0.05),
            ("first", 250, 0.05),
            ("tie", 250, 0.05),
            ("uncertain", 250, 0.8),
        ] {
            best.consider(clip(name, "happy", frames, 3000, unknown).unwrap());
        }
        let mut file = Winners::default();
        file.consider(clip("other", "sad", 60, 3000, 0.05).unwrap());
        best.merge(file);
        assert_eq!(best.clips.len(), 2);
        assert_eq!(best.count, 5);
        assert_eq!(best.base().unwrap().info.source, "first");
        assert_eq!(best.base().unwrap().pcm[0], 12000);
        assert_eq!(best.clips[1].info.source, "other");
        best.consider(clip("base", "neutral", 50, 3000, 0.05).unwrap());
        assert_eq!(best.base().unwrap().info.source, "base");
    }
}
