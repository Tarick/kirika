//! Tensor access and the causal attention common to the codec and talker.
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;
use tch::{Device, Kind, Tensor};

pub struct Weights(pub BTreeMap<String, Tensor>);

impl Weights {
    pub fn get(&self, name: &str, shape: &[i64]) -> Result<&Tensor> {
        let t = self
            .0
            .get(name)
            .with_context(|| format!("missing {name}"))?;
        ensure!(t.size() == shape, "invalid dimensions for {name}");
        Ok(t)
    }

    pub fn linear(&self, x: &Tensor, name: &str, out: i64, bias: bool) -> Result<Tensor> {
        let input = *x.size().last().context("linear layer needs a matrix")?;
        let w = self.get(&format!("{name}.weight"), &[out, input])?;
        let b = if bias {
            Some(self.get(&format!("{name}.bias"), &[out])?)
        } else {
            None
        };
        Ok(x.linear(w, b))
    }

    // Qwen normalizes Q and K per head. Mimi has ordinary multi-head attention.
    pub fn attention(&self, x: &Tensor, name: &str, rope: &Rotary, qwen: bool) -> Result<Tensor> {
        let (b, t, width) = x.size3()?;
        let (heads, d) = if qwen { (16, 128) } else { (8, 64) };
        let project = |kind: &str, count| -> Result<Tensor> {
            let projected = self.linear(x, &format!("{name}.{kind}_proj"), count * d, false)?;
            let y = projected.view([b, t, count, d]).transpose(1, 2);
            let y = if qwen && kind != "v" {
                let w = self.get(&format!("{name}.{kind}_norm.weight"), &[d])?;
                y.rms_norm([d], Some(w), 1e-6)
            } else {
                y
            };
            Ok(if kind == "v" { y } else { rope.apply(&y) })
        };
        let q = project("q", heads)?;
        let expand = |x: Tensor| {
            if qwen {
                x.repeat_interleave_self_int(2, 1, None)
            } else {
                x
            }
        };
        let k = expand(project("k", 8)?);
        let v = expand(project("v", 8)?);
        let out = Tensor::scaled_dot_product_attention(
            &q,
            &k,
            &v,
            None::<&Tensor>,
            0.,
            true,
            None,
            false,
        )
        .transpose(1, 2)
        .contiguous()
        .view([b, t, heads * d]);
        self.linear(&out, &format!("{name}.o_proj"), width, false)
    }

    pub fn transformer(&self, mut x: Tensor, name: &str, layers: usize) -> Result<Tensor> {
        // All three M-RoPE position channels coincide for a single speech sequence.
        let rope = Rotary::new(x.size()[1], 128, 1_000_000., x.device());
        let norm = |x: &Tensor, key: &str| -> Result<Tensor> {
            let w = self.get(&format!("{key}.weight"), &[1024])?;
            Ok(x.rms_norm([1024], Some(w), 1e-6))
        };
        for i in 0..layers {
            let prefix = format!("{name}.layers.{i}");
            let h = norm(&x, &format!("{prefix}.input_layernorm"))?;
            let h = self.attention(&h, &format!("{prefix}.self_attn"), &rope, true)?;
            // Out-of-place residuals preserve the saved activations for backward.
            let residual = x + h;
            let z = norm(&residual, &format!("{prefix}.post_attention_layernorm"))?;
            let mlp =
                |x, proj, width| self.linear(x, &format!("{prefix}.mlp.{proj}_proj"), width, false);
            let gated = mlp(&z, "gate", 3072)?.silu() * mlp(&z, "up", 3072)?;
            x = residual + mlp(&gated, "down", 1024)?;
        }
        norm(&x, &format!("{name}.norm"))
    }
}

pub struct Rotary {
    sin: Tensor,
    cos: Tensor,
}

impl Rotary {
    pub fn new(length: i64, dim: i64, theta: f64, device: Device) -> Self {
        let options = (Kind::Float, device);
        let freq = (Tensor::arange(dim / 2, options) * (-2. * theta.ln() / dim as f64)).exp();
        let phase = Tensor::arange(length, options).outer(&freq).repeat([1, 2]);
        Self {
            sin: phase.sin(),
            cos: phase.cos(),
        }
    }

    fn apply(&self, x: &Tensor) -> Tensor {
        let halves = x.chunk(2, -1);
        let rotated = Tensor::cat(&[&halves[1].neg(), &halves[0]], -1);
        x * &self.cos + rotated * &self.sin
    }
}
