//! Frozen Mimi encoder in the Qwen3-TTS 12 Hz tokenizer. Only the first
//! semantic codebook and first 15 acoustic codebooks feed the talker.
use crate::layers::{Rotary, Weights};
use anyhow::{Result, ensure};
use std::path::Path;
use tch::{Device, Kind, Tensor};

pub fn load(path: &Path, device: Device) -> Result<Weights> {
    let tensors = Tensor::read_safetensors(path)?
        .into_iter()
        .filter(|(name, _)| name.starts_with("encoder."))
        .map(|(name, t)| (name, t.to_device(device)))
        .collect();
    Ok(Weights(tensors))
}

fn conv(w: &Weights, x: &Tensor, name: &str, out: i64, kernel: i64, stride: i64) -> Result<Tensor> {
    let weight = w.get(&format!("{name}.conv.weight"), &[out, x.size()[1], kernel])?;
    let padding = [kernel - stride, (stride - x.size()[2] % stride) % stride];
    let (padded, bias) = if name == "encoder.downsample" {
        (x.replication_pad1d(padding), None)
    } else {
        (
            x.constant_pad_nd(padding),
            Some(w.get(&format!("{name}.conv.bias"), &[out])?),
        )
    };
    Ok(padded.conv1d(weight, bias, stride, 0, 1, 1))
}

fn features(w: &Weights, pcm: &Tensor) -> Result<Tensor> {
    let mut x = conv(w, pcm, "encoder.encoder.layers.0", 64, 7, 1)?;
    for (i, stride) in [4, 5, 6, 8].into_iter().enumerate() {
        let channels = x.size()[1];
        let prefix = format!("encoder.encoder.layers.{}.block", 3 * i + 1);
        let hidden = conv(w, &x.elu(), &format!("{prefix}.1"), channels / 2, 3, 1)?;
        x += conv(w, &hidden.elu(), &format!("{prefix}.3"), channels, 1, 1)?;
        let downsample = format!("encoder.encoder.layers.{}", 3 * i + 3);
        x = conv(w, &x.elu(), &downsample, channels * 2, 2 * stride, stride)?;
    }
    let mut x = conv(w, &x.elu(), "encoder.encoder.layers.14", 512, 3, 1)?.transpose(1, 2);
    let rope = Rotary::new(x.size()[1], 64, 10_000., x.device());
    for i in 0..8 {
        let name = format!("encoder.encoder_transformer.layers.{i}");
        let norm = |x: &Tensor, key: &str| -> Result<Tensor> {
            let weight = w.get(&format!("{name}.{key}.weight"), &[512])?;
            let bias = w.get(&format!("{name}.{key}.bias"), &[512])?;
            Ok(x.layer_norm([512], Some(weight), Some(bias), 1e-5, false))
        };
        let h = norm(&x, "input_layernorm")?;
        x += w.attention(&h, &format!("{name}.self_attn"), &rope, false)?
            * w.get(&format!("{name}.self_attn_layer_scale.scale"), &[512])?;
        let h = norm(&x, "post_attention_layernorm")?;
        let h = w
            .linear(&h, &format!("{name}.mlp.fc1"), 2048, false)?
            .gelu("none");
        x += w.linear(&h, &format!("{name}.mlp.fc2"), 512, false)?
            * w.get(&format!("{name}.mlp_layer_scale.scale"), &[512])?;
    }
    Ok(
        conv(w, &x.transpose(1, 2), "encoder.downsample", 512, 4, 2)?
            .squeeze_dim(0)
            .transpose(0, 1),
    )
}

fn quantize(w: &Weights, x: &Tensor) -> Result<Tensor> {
    let mut codes = Vec::with_capacity(16);
    for (kind, count) in [("semantic", 1), ("acoustic", 15)] {
        let name = format!("encoder.quantizer.{kind}_residual_vector_quantizer");
        let weight = w.get(&format!("{name}.input_proj.weight"), &[256, 512, 1])?;
        let mut residual = x.matmul(&weight.squeeze_dim(2).tr());
        for i in 0..count {
            let prefix = format!("{name}.layers.{i}.codebook");
            let usage = w.get(&format!("{prefix}.cluster_usage"), &[2048])?;
            let sum = w.get(&format!("{prefix}.embed_sum"), &[2048, 256])?;
            let centers = sum / usage.clamp_min(1e-5).unsqueeze(1);
            let ids = Tensor::cdist(&residual, &centers, 2., None).argmin(-1, false);
            residual -= centers.index_select(0, &ids);
            codes.push(ids);
        }
    }
    Ok(Tensor::stack(&codes, 1))
}

pub fn encode(weights: &Weights, path: &Path, device: Device) -> Result<Tensor> {
    let mut wav = hound::WavReader::open(path)?;
    let spec = wav.spec();
    ensure!(
        spec.sample_rate == 24000
            && spec.channels == 1
            && spec.bits_per_sample == 16
            && spec.sample_format == hound::SampleFormat::Int
            && (24000..=24_000 * 60).contains(&wav.duration()),
        "expected 1–60 seconds of 24 kHz mono PCM16"
    );
    let samples = wav.samples::<i16>().collect::<hound::Result<Vec<_>>>()?;
    ensure!(samples.iter().any(|&s| s != 0), "silent training clip");
    let pcm = Tensor::from_slice(&samples)
        .to_device(device)
        .to_kind(Kind::Float)
        .view([1, 1, -1])
        / 32768.;
    let x = features(weights, &pcm)?;
    ensure!(
        x.size()[0] == samples.len().div_ceil(1920) as i64
            && x.isfinite().all().int64_value(&[]) != 0,
        "invalid codec features"
    );
    quantize(weights, &x)
}
