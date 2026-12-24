//! Teacher forcing for Qwen3-TTS 0.6B. Each example has variable length;
// one clip per optimization step avoids padding text and codec frames.
use crate::{data::Sample, layers::Weights};
use anyhow::Result;
use tch::{Kind, Tensor};

pub const CODEC_TABLE: &str = "talker.model.codec_embedding.weight";
const PREDICTOR: &str = "talker.code_predictor.model";

fn channels(text: &[i64], frames: usize) -> (Vec<i64>, Vec<i64>) {
    // <|im_start|>assistant\n, four TTS pads, BOS, transcript, EOS.
    let mut words = vec![151644, 77091, 198, 151671, 151671, 151671, 151671, 151672];
    words.extend_from_slice(text);
    words.push(151673);
    words.resize(words.len() + 1 + frames, 151671);
    // The first three positions have no codec input. Position 6 is the
    // reference embedding. Codec BOS immediately precedes the first frame.
    let mut prompt = vec![2155, 2156, 2157];
    prompt.resize(prompt.len() + text.len() + 2, 2148);
    prompt.push(2149);
    (words, prompt)
}

fn inputs(w: &Weights, sample: &Sample, speaker: &Tensor) -> Result<(Tensor, Vec<Tensor>)> {
    let codes = &sample.codes;
    let device = codes.device();
    let (words, prompt) = channels(&sample.text, codes.size()[0] as usize);
    let table = w.get("talker.model.text_embedding.weight", &[151936, 2048])?;
    let text = table.index_select(0, &Tensor::from_slice(&words).to_device(device));
    // Base 0.6B has a 2048-wide text encoder and a 1024-wide talker.
    let h = w
        .linear(&text, "talker.text_projection.linear_fc1", 2048, true)?
        .silu();
    let text = w.linear(&h, "talker.text_projection.linear_fc2", 1024, true)?;
    let codec = w.get(CODEC_TABLE, &[3072, 1024])?;
    let prompt = codec.index_select(0, &Tensor::from_slice(&prompt).to_device(device));
    let mut groups = vec![codec.index_select(0, &codes.select(1, 0))];
    for group in 1..16 {
        let key = format!("{PREDICTOR}.codec_embedding.{}.weight", group - 1);
        let table = w.get(&key, &[2048, 1024])?;
        groups.push(table.index_select(0, &codes.select(1, group)));
    }
    let audio = Tensor::stack(&groups, 0).sum_dim_intlist(0, false, Kind::Float);
    let conditioning = Tensor::cat(
        &[
            Tensor::zeros([3, 1024], (Kind::Float, device)),
            prompt.narrow(0, 0, 3),
            speaker.unsqueeze(0),
            prompt.narrow(0, 3, prompt.size()[0] - 3),
            audio,
        ],
        0,
    );
    Ok(((text + conditioning).unsqueeze(0), groups))
}

fn prediction_states(hidden: &Tensor, frames: i64) -> (Tensor, Tensor) {
    // Both heads predict frame t from the preceding state, starting at codec
    // BOS. The state after the last frame predicts only the primary EOS.
    let primary = hidden.narrow(0, hidden.size()[0] - frames - 1, frames + 1);
    let acoustic = primary.narrow(0, 0, frames);
    (primary, acoustic)
}

pub fn loss(w: &Weights, sample: &Sample, speaker: &Tensor) -> Result<Tensor> {
    let codes = &sample.codes;
    let frames = codes.size()[0];
    let (input, mut groups) = inputs(w, sample, speaker)?;
    let hidden = w.transformer(input, "talker.model", 28)?.squeeze_dim(0);
    let (primary_states, acoustic_states) = prediction_states(&hidden, frames);
    let logits = w.linear(&primary_states, "talker.codec_head", 3072, false)?;
    let labels = Tensor::cat(
        &[
            codes.select(1, 0),
            Tensor::from_slice(&[2150i64]).to_device(codes.device()),
        ],
        0,
    );
    let primary = logits.cross_entropy_for_logits(&labels);

    // Within each frame, condition on the talker state and groups 0..14
    // to predict groups 1..15. Each group uses its own vocabulary head.
    groups.truncate(15);
    groups.insert(0, acoustic_states);
    let states = w.transformer(Tensor::stack(&groups, 1), PREDICTOR, 5)?;
    let mut heads = Vec::with_capacity(15);
    for i in 0..15 {
        let name = format!("talker.code_predictor.lm_head.{i}");
        heads.push(w.linear(&states.select(1, i + 1), &name, 2048, false)?);
    }
    let logits = Tensor::stack(&heads, 1).view([-1, 2048]);
    let labels = codes.narrow(1, 1, 15).reshape([-1]);
    Ok(primary + logits.cross_entropy_for_logits(&labels) * 0.3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acoustic_predictions_use_bos_then_only_completed_frames() -> Result<()> {
        // Distinct markers for the prompt, codec BOS and three audio frames.
        let hidden = Tensor::from_slice(&[-2i64, -1, 0, 1, 2]);
        let (primary, acoustic) = prediction_states(&hidden, 3);
        assert_eq!(Vec::<i64>::try_from(&primary)?, [-1, 0, 1, 2]);
        assert_eq!(Vec::<i64>::try_from(&acoustic)?, [-1, 0, 1]);
        Ok(())
    }

    #[test]
    fn text_and_codec_bos_eos_align_with_the_reference_and_audio() {
        let (words, prompt) = channels(&[1, 2], 3);
        assert_eq!(
            &words[7..],
            [151672, 1, 2, 151673, 151671, 151671, 151671, 151671]
        );
        assert_eq!(prompt, [2155, 2156, 2157, 2148, 2148, 2148, 2148, 2149]);
        assert_eq!(words.len(), 3 + prompt.len() + 1 + 3);
    }
}
