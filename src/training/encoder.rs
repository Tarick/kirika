//! Frozen ECAPA-TDNN speaker encoder from the Qwen3-TTS Base snapshot.
//! Activations are (channels, frames) throughout. No resampling or padding
//! across examples: the importer already provides mono 24 kHz recordings.
use super::weights::Weights;
use anyhow::{Result, ensure};
use ndarray::{Array1, Array2, Axis, concatenate, s};
use realfft::RealFftPlanner;
use std::{f32::consts::TAU, path::Path};

type Features = Array2<f32>;

fn reflect(i: usize, pad: usize, len: usize) -> usize {
    let j = i.abs_diff(pad);
    if j < len { j } else { 2 * len - 2 - j }
}

// Slaney's piecewise linear/log scale, with area-normalized triangles.
fn filters() -> Features {
    let edge = |n: usize| {
        let step = 6.4_f32.ln() / 27.;
        let mel = n as f32 * (15. + 12_f32.ln() / step) / 129.;
        if mel < 15. {
            mel * 1000. / 15.
        } else {
            1000. * ((mel - 15.) * step).exp()
        }
    };
    Features::from_shape_fn((128, 513), |(band, bin)| {
        let (lo, mid, hi) = (edge(band), edge(band + 1), edge(band + 2));
        let hz = bin as f32 * 24000. / 1024.;
        ((hz - lo) / (mid - lo)).min((hi - hz) / (hi - mid)).max(0.) * 2. / (hi - lo)
    })
}

fn log_mel(pcm: &[f32]) -> Result<Features> {
    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(1024);
    let mut input = fft.make_input_vec();
    let mut output = fft.make_output_vec();
    let mut scratch = fft.make_scratch_vec();
    let window = Array1::from_shape_fn(1024, |i| 0.5 - 0.5 * (TAU * i as f32 / 1024.).cos());
    let mut spectrum = Features::zeros((513, pcm.len() / 256));
    for (frame, mut column) in spectrum.columns_mut().into_iter().enumerate() {
        for (i, x) in input.iter_mut().enumerate() {
            *x = window[i] * pcm[reflect(frame * 256 + i, 384, pcm.len())];
        }
        fft.process_with_scratch(&mut input, &mut output, &mut scratch)?;
        for (x, bin) in column.iter_mut().zip(&output) {
            *x = (bin.norm_sqr() + 1e-9).sqrt();
        }
    }
    Ok(filters().dot(&spectrum).mapv_into(|x| x.max(1e-5).ln()))
}

fn relu(x: Features) -> Features {
    x.mapv_into(|v| v.max(0.))
}

impl Weights {
    fn conv(
        &self,
        name: &str,
        x: &Features,
        out: usize,
        kernel: usize,
        dilation: usize,
    ) -> Result<Features> {
        let (w, b) = self.layer(name, x.nrows(), out, kernel)?;
        let columns;
        let input = if kernel == 1 {
            x
        } else {
            let pad = kernel / 2 * dilation;
            columns = Features::from_shape_fn((x.nrows() * kernel, x.ncols()), |(r, t)| {
                x[[
                    r / kernel,
                    reflect(t + (r % kernel) * dilation, pad, x.ncols()),
                ]]
            });
            &columns
        };
        Ok(w.dot(input) + b.insert_axis(Axis(1)))
    }

    fn block(&self, index: usize, x: &Features) -> Result<Features> {
        let prefix = format!("blocks.{index}");
        let mut parts = relu(self.conv(&format!("{prefix}.tdnn1.conv"), x, 512, 1, 1)?);
        // The first group passes through. Each group after the second takes
        // the previous convolution output as an additional residual.
        for group in 1..8 {
            let start = group * 64;
            let mut part = parts.slice(s![start..start + 64, ..]).to_owned();
            if group > 1 {
                part += &parts.slice(s![start - 64..start, ..]);
            }
            let layer = format!("{prefix}.res2net_block.blocks.{}.conv", group - 1);
            let y = relu(self.conv(&layer, &part, 64, 3, index + 1)?);
            parts.slice_mut(s![start..start + 64, ..]).assign(&y);
        }
        let y = relu(self.conv(&format!("{prefix}.tdnn2.conv"), &parts, 512, 1, 1)?);
        let mean = y.sum_axis(Axis(1)).insert_axis(Axis(1)) / y.ncols() as f32;
        let gate = relu(self.conv(&format!("{prefix}.se_block.conv1"), &mean, 128, 1, 1)?);
        let gate = self.conv(&format!("{prefix}.se_block.conv2"), &gate, 512, 1, 1)?;
        Ok(x + y * gate.mapv_into(|v| 1. / (1. + (-v).exp())))
    }

    fn pool(&self, x: &Features) -> Result<Features> {
        let mut context = Features::zeros((3 * x.nrows(), x.ncols()));
        for (i, row) in x.rows().into_iter().enumerate() {
            let mean = row.sum() / row.len() as f32;
            let var = row.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / row.len() as f32;
            context.row_mut(i).assign(&row);
            context.row_mut(i + x.nrows()).fill(mean);
            context
                .row_mut(i + 2 * x.nrows())
                .fill(var.max(1e-12).sqrt());
        }
        let h = relu(self.conv("asp.tdnn.conv", &context, 128, 1, 1)?).mapv_into(f32::tanh);
        let mut attention = self.conv("asp.conv", &h, 1536, 1, 1)?;
        let mut stats = Features::zeros((2 * x.nrows(), 1));
        for (i, mut weights) in attention.rows_mut().into_iter().enumerate() {
            let max = weights.fold(f32::NEG_INFINITY, |m, v| m.max(*v));
            weights.mapv_inplace(|v| (v - max).exp());
            weights /= weights.sum();
            let row = x.row(i);
            let mean = row.dot(&weights);
            let var = row
                .iter()
                .zip(weights)
                .map(|(v, w)| *w * (v - mean).powi(2))
                .sum::<f32>();
            stats[[i, 0]] = mean;
            stats[[i + x.nrows(), 0]] = var.max(1e-12).sqrt();
        }
        Ok(stats)
    }

    pub fn encode(&self, path: &Path) -> Result<Array1<f32>> {
        crate::audio::validate_reference(path)?;
        let pcm = hound::WavReader::open(path)?
            .samples::<i16>()
            .map(|v| v.map(|s| f32::from(s) / 32768.))
            .collect::<hound::Result<Vec<_>>>()?;
        ensure!(pcm.len() >= 24000, "short speaker recording");
        let initial = relu(self.conv("blocks.0.conv", &log_mel(&pcm)?, 512, 5, 1)?);
        let first = self.block(1, &initial)?;
        let second = self.block(2, &first)?;
        let third = self.block(3, &second)?;
        let combined = concatenate![Axis(0), first, second, third];
        let features = relu(self.conv("mfa.conv", &combined, 1536, 1, 1)?);
        Ok(self
            .conv("fc", &self.pool(&features)?, 1024, 1, 1)?
            .column(0)
            .to_owned())
    }
}
