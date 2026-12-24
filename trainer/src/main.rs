//! Optional Rust/LibTorch companion for `kirika voices train --method full`.
mod codec;
mod data;
mod layers;
#[path = "../../src/training/protocol.rs"]
mod protocol;
mod talker;

use anyhow::{Context, Result, ensure};
use layers::Weights;
use protocol::{Job, Report};
use std::io;
use tch::{COptimizer, Device, Kind, Tensor};

fn optimizer(weights: &Weights, learning_rate: f64) -> Result<COptimizer> {
    let mut opt = COptimizer::adamw(learning_rate, 0.9, 0.999, 0.01, 1e-8, false)?;
    for p in weights.0.values() {
        opt.add_parameters(p, 0)?;
    }
    Ok(opt)
}

fn clip_gradients(weights: &Weights) -> Result<()> {
    let mut norms = Vec::with_capacity(weights.0.len());
    for (name, p) in &weights.0 {
        let grad = p.grad();
        ensure!(grad.defined(), "training graph omitted {name}");
        norms.push(grad.norm());
    }
    let norm = Tensor::stack(&norms, 0).norm().double_value(&[]);
    ensure!(
        norm.is_finite() && norm > 0.,
        "invalid gradient norm {norm}"
    );
    if norm > 1. {
        for p in weights.0.values() {
            let _ = p.grad().f_mul_scalar_(1. / (norm + 1e-6))?;
        }
    }
    Ok(())
}

fn train(job: Job) -> Result<Report> {
    ensure!(
        job.epochs > 0 && !job.examples.is_empty(),
        "empty training job"
    );
    ensure!(
        job.learning_rate.is_finite() && job.learning_rate > 0.,
        "invalid learning rate"
    );
    ensure!(job.speaker_slot == 3000, "incorrect Qwen speaker slot");
    let device = if job.cuda {
        ensure!(
            tch::Cuda::is_available(),
            "CUDA requested but unavailable in this LibTorch runtime"
        );
        Device::Cuda(0)
    } else {
        Device::Cpu
    };
    let samples = tch::no_grad(|| data::prepare(&job, device))?;
    let path = job.checkpoint.join("model.safetensors");
    let mut weights = Weights(Default::default());
    for (name, t) in Tensor::read_safetensors(path)? {
        ensure!(
            name.starts_with("talker.") && t.kind() == Kind::BFloat16,
            "unexpected tensor {name}"
        );
        // FP32 master weights retain updates smaller than one BF16 step.
        let parameter = t
            .to_device(device)
            .to_kind(Kind::Float)
            .set_requires_grad(true);
        weights.0.insert(name, parameter);
    }
    let slot = job.speaker_slot as i64;
    let speaker = weights
        .get(talker::CODEC_TABLE, &[3072, 1024])?
        .get(slot)
        .detach()
        .copy();
    let opt = optimizer(&weights, job.learning_rate)?;
    let mut report = Report {
        steps: 0,
        first_loss: 0.,
        last_loss: 0.,
    };
    for epoch in 1..=job.epochs {
        let order = Tensor::randperm(samples.len() as i64, (Kind::Int64, Device::Cpu));
        for index in Vec::<i64>::try_from(&order)? {
            opt.zero_grad()?;
            let loss = talker::loss(&weights, &samples[index as usize], &speaker)?;
            let value = loss.double_value(&[]);
            ensure!(value.is_finite(), "non-finite training loss");
            loss.f_backward()?;
            clip_gradients(&weights)?;
            opt.step()?;
            if report.steps == 0 {
                report.first_loss = value;
            }
            report.steps += 1;
            report.last_loss = value;
            eprintln!(
                "Epoch {epoch}/{} step {} loss {value:.5}",
                job.epochs, report.steps
            );
        }
    }
    drop(opt);
    let _guard = tch::no_grad_guard();
    // The conditioning vector is fixed, including across AdamW weight decay.
    weights
        .get(talker::CODEC_TABLE, &[3072, 1024])?
        .get(slot)
        .copy_(&speaker);
    let mut output = Vec::with_capacity(weights.0.len());
    for (name, t) in weights.0 {
        let saved = t.to_kind(Kind::BFloat16).to_device(Device::Cpu);
        ensure!(
            saved.isfinite().all().int64_value(&[]) != 0,
            "non-finite tensor {name}"
        );
        output.push((name, saved));
    }
    Tensor::write_safetensors(&output, job.checkpoint.join("trained.safetensors"))?;
    Ok(report)
}

fn main() -> Result<()> {
    let job = serde_json::from_reader(io::stdin().lock())
        .context("run via kirika voices train --method full")?;
    let report = train(job)?;
    serde_json::to_writer(io::stdout().lock(), &report)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipped_gradients_update_all_parameters() -> Result<()> {
        let a = Tensor::from(3f32).set_requires_grad(true);
        let b = Tensor::from(4f32).set_requires_grad(true);
        let weights = Weights(
            [
                ("a".into(), a.shallow_clone()),
                ("b".into(), b.shallow_clone()),
            ]
            .into(),
        );
        let opt = optimizer(&weights, 0.01)?;
        (&a * &a + &b * &b).f_backward()?;
        clip_gradients(&weights)?;
        assert!((a.grad().double_value(&[]) - 0.6).abs() < 1e-5);
        assert!((b.grad().double_value(&[]) - 0.8).abs() < 1e-5);
        opt.step()?;
        assert!(a.double_value(&[]) < 3. && b.double_value(&[]) < 4.);
        Ok(())
    }

    #[test]
    fn invalid_gradients_fail_before_an_optimizer_step() -> Result<()> {
        let a = Tensor::from(2f32).set_requires_grad(true);
        let weights = Weights([("a".into(), a.shallow_clone())].into());
        assert!(clip_gradients(&weights).is_err());
        (&a * f64::NAN).f_backward()?;
        assert!(clip_gradients(&weights).is_err());
        Ok(())
    }
}
