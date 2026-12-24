use crate::{codec, protocol::Job};
use anyhow::{Context, Result, ensure};
use std::path::Path;
use tch::{Device, Tensor};
use tokenizers::{
    Model, SplitDelimiterBehavior, Tokenizer,
    models::bpe::BPE,
    normalizers::unicode::NFC,
    pre_tokenizers::{
        byte_level::ByteLevel,
        sequence::Sequence,
        split::{Split, SplitPattern},
    },
};

pub struct Sample {
    pub text: Vec<i64>,
    pub codes: Tensor,
}

fn tokenizer(dir: &Path) -> Result<Tokenizer> {
    let vocab = dir.join("vocab.json");
    let merges = dir.join("merges.txt");
    let model = BPE::from_file(
        vocab.to_str().context("non-UTF8 vocab path")?,
        merges.to_str().context("non-UTF8 merges path")?,
    )
    .build()
    .map_err(anyhow::Error::from_boxed)?;
    ensure!(
        model.token_to_id("assistant") == Some(77091) && model.token_to_id("Ċ") == Some(198),
        "expected Qwen2 byte-level vocabulary"
    );
    let mut tokenizer = Tokenizer::new(model);
    // Qwen2 splits each digit separately, including in Japanese text.
    let pattern = r"(?i:'s|'t|'re|'ve|'m|'ll|'d)|[^\r\n\p{L}\p{N}]?\p{L}+|\p{N}| ?[^\s\p{L}\p{N}]+[\r\n]*|\s*[\r\n]+|\s+(?!\S)|\s+";
    let split = Split::new(
        SplitPattern::Regex(pattern.into()),
        SplitDelimiterBehavior::Isolated,
        false,
    )
    .map_err(anyhow::Error::from_boxed)?;
    tokenizer.with_normalizer(Some(NFC));
    tokenizer.with_pre_tokenizer(Some(Sequence::new(vec![
        split.into(),
        ByteLevel::new(false, false, false).into(),
    ])));
    Ok(tokenizer)
}

pub fn prepare(job: &Job, device: Device) -> Result<Vec<Sample>> {
    let tokenizer = tokenizer(&job.checkpoint)?;
    let path = job.checkpoint.join("speech_tokenizer/model.safetensors");
    let weights = codec::load(&path, device)?;
    let mut samples = Vec::with_capacity(job.examples.len());
    for (i, example) in job.examples.iter().enumerate() {
        eprintln!("Encoding audio and text [{}/{}]", i + 1, job.examples.len());
        let tokens = tokenizer
            .encode(example.text.trim(), false)
            .map_err(anyhow::Error::from_boxed)?;
        let text: Vec<_> = tokens.get_ids().iter().copied().map(i64::from).collect();
        ensure!(
            !text.is_empty() && text.iter().all(|&id| id < 151936),
            "invalid text tokens"
        );
        let codes = codec::encode(&weights, &example.audio, device)
            .with_context(|| format!("encode recording on row {}", i + 1))?;
        samples.push(Sample { text, codes });
    }
    Ok(samples)
}
