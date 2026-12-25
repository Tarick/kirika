//! Optional offline training. Only the finished CustomVoice GGUF goes to audio.cpp.
mod encoder;
mod protocol;
mod weights;
use crate::catalog::{checkpoint_file, checkpoint_files};
pub(crate) use weights::Weights as SpeakerEncoder;

use crate::{Family, private_dir, process, setup, speech, validate_text, voices, xdg};
use anyhow::{Context, Result, ensure};
use clap::{Args, ValueEnum};
use ndarray::Array1;
use protocol::{Example, Job, Report};
use rustix::fs::{CWD, RenameFlags, renameat_with};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Seek},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
};

const MODEL: &str = "qwen3-tts-0.6b";

#[derive(Clone, Copy, PartialEq, ValueEnum)]
pub(crate) enum Method {
    Embedding,
    Full,
}

impl Method {
    pub(crate) fn directory(self) -> &'static str {
        match self {
            Self::Embedding => MODEL,
            Self::Full => "qwen3-tts-0.6b-full",
        }
    }
}

#[derive(Args)]
struct Target {
    /// Imported voice name.
    #[arg(value_parser = speech::voice_name)]
    name: String,
    /// Training model family.
    #[arg(long, default_value = MODEL, value_parser = [MODEL])]
    model: String,
    /// Fit a speaker embedding or fine-tune all talker weights using transcripts.
    #[arg(long, value_enum, default_value = "embedding")]
    method: Method,
}

#[derive(Args)]
pub struct Train {
    #[command(flatten)]
    target: Target,
    /// Local Qwen3-TTS 0.6B Base snapshot. Defaults to the qwen-base-bf16 package.
    #[arg(long)]
    base: Option<PathBuf>,
    /// Dataset passes for full training, or robust averaging iterations for embedding.
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u32).range(1..))]
    epochs: u32,
    /// Rust fine-tuning executable (defaults to kirika-qwen-train on PATH).
    #[arg(long)]
    trainer: Option<PathBuf>,
    /// LibTorch device for full training. Defaults to cpu.
    #[arg(long, value_parser = ["cpu", "cuda"])]
    train_device: Option<String>,
    /// AdamW learning rate for full training (default 2e-6).
    #[arg(long)]
    learning_rate: Option<f64>,
}

#[derive(Args)]
pub struct Export {
    /// Also register the exported model for notification speech.
    #[arg(long)]
    register: bool,
    /// Public voice and model name for --register, e.g. assistant-full.
    #[arg(long, requires="register",value_parser=speech::voice_name)]
    alias: Option<String>,
    #[command(flatten)]
    target: Target,
    /// Override the managed audio.cpp converter or audiocpp_gguf on PATH.
    #[arg(long)]
    converter: Option<PathBuf>,
    #[arg(long, default_value = "q8_0", value_parser = ["q8_0", "q4_k", "f16"])]
    quant: String,
}

#[derive(Deserialize)]
struct Row {
    audio: String,
    text: String,
    ref_audio: String,
}

fn directory(path: &Path) -> Result<()> {
    ensure!(
        path.symlink_metadata()?.is_dir(),
        "expected a regular directory at {}",
        path.display()
    );
    Ok(())
}

fn regular(path: &Path) -> Result<()> {
    let stat = path
        .symlink_metadata()
        .with_context(|| format!("missing {}", path.display()))?;
    ensure!(
        stat.is_file() && stat.len() > 0,
        "expected a nonempty regular file at {}",
        path.display()
    );
    Ok(())
}

fn dataset(dir: &Path) -> Result<Vec<Example>> {
    directory(dir).context("import the voice with --keep-dataset first")?;
    let manifest = dir.join("train.jsonl");
    regular(&manifest)?;
    let mut clips = Vec::new();
    for line in BufReader::new(fs::File::open(manifest)?).lines() {
        let count = clips.len() + 1;
        let row: Row = serde_json::from_str(&line?)
            .with_context(|| format!("invalid training row {count}"))?;
        validate_text(&row.text).with_context(|| format!("invalid transcript on row {count}"))?;
        ensure!(
            row.ref_audio == "../reference.wav" && crate::model::dataset_clip(&row.audio),
            "invalid recording path on row {count}"
        );
        let path = dir.join(row.audio);
        regular(&path)?;
        clips.push(Example {
            audio: path,
            text: row.text,
        });
    }
    ensure!(!clips.is_empty(), "empty training dataset");
    Ok(clips)
}

fn new_path(path: &Path) -> Result<()> {
    ensure!(
        setup::absent(path)?,
        "refusing to replace {}",
        path.display()
    );
    Ok(())
}

fn checkpoint(dir: &Path, name: &str) -> Result<()> {
    directory(dir)?;
    directory(&dir.join("speech_tokenizer"))?;
    for file in checkpoint_files() {
        regular(&dir.join(file))?;
    }
    let config: Value = serde_json::from_slice(&fs::read(dir.join(checkpoint_file("config")))?)?;
    ensure!(
        config["tts_model_type"] == "custom_voice"
            && config["tts_model_size"] == "0b6"
            && config["talker_config"]["spk_id"][name.to_ascii_lowercase()] == weights::SLOT,
        "invalid Qwen3-TTS 0.6B checkpoint for {name}"
    );
    Ok(())
}

// Fit the new speaker row while freezing the multilingual talker. Iteratively
// reweighted least squares minimizes the smoothed sum of Euclidean distances.
// Outlier clips have less influence than in an arithmetic mean.
fn fit(examples: &[Array1<f32>], epochs: u32) -> Result<Array1<f32>> {
    let first = examples.first().context("empty training dataset")?;
    let mut center = Array1::zeros(first.len());
    for row in examples {
        ensure!(
            row.len() == center.len() && row.iter().all(|v| v.is_finite()),
            "invalid speaker embedding"
        );
        center += row;
    }
    center /= examples.len() as f32;
    for _ in 0..epochs {
        let mut next = Array1::zeros(center.len());
        let mut total = 0.;
        for row in examples {
            let delta = row - &center;
            let weight = 1. / (delta.dot(&delta) + 1e-6).sqrt();
            next.scaled_add(weight, row);
            total += weight;
        }
        next /= total;
        if next == center {
            break;
        }
        center = next;
    }
    Ok(center)
}

pub async fn train(opts: Train) -> Result<()> {
    let method = opts.target.method;
    ensure!(
        method == Method::Full
            || (opts.trainer.is_none()
                && opts.train_device.is_none()
                && opts.learning_rate.is_none()),
        "--trainer, --train-device and --learning-rate require --method full"
    );
    // Each update uses one clip, without gradient accumulation.
    let learning_rate = opts.learning_rate.unwrap_or(2e-6);
    ensure!(
        learning_rate.is_finite() && learning_rate > 0.,
        "expected a positive learning rate"
    );
    let name = opts.target.name;
    let voice = voices::installed(&name)?;
    voices::Reference::load(&voice)?;
    let clips = dataset(&voice.join("dataset"))?;
    let count = clips.len();
    let base = match opts.base {
        Some(path) => path,
        None => setup::package_path("qwen-base-bf16")?,
    };
    let mut config: Value = serde_json::from_slice(
        &fs::read(base.join(checkpoint_file("config")))
            .context("run kirika models download qwen-base-bf16 or supply --base PATH to a local Qwen3-TTS 0.6B Base snapshot")?,
    )?;
    ensure!(
        config["tts_model_type"] == "base" && config["tts_model_size"] == "0b6",
        "expected Qwen3-TTS 0.6B Base"
    );
    for file in checkpoint_files() {
        ensure!(
            base.join(file).is_file(),
            "incomplete Base snapshot, missing {file}"
        );
    }
    let parent = voice.join("trained");
    private_dir(&parent)?;
    directory(&parent)?;
    let dest = parent.join(method.directory());
    new_path(&dest)?;
    let stage = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(&parent)?;
    let output = stage.path().join("checkpoint");
    private_dir(&output)?;
    let weights = weights::Weights::open(&base.join(checkpoint_file("weights")))?;
    let speaker = match method {
        Method::Full => weights.encode(&voice.join("reference.wav"))?,
        Method::Embedding => {
            let mut examples = Vec::with_capacity(count);
            for (index, clip) in clips.iter().enumerate() {
                eprintln!("Encoding {name} [{}/{count}]", index + 1);
                examples.push(weights.encode(&clip.audio)?);
                tokio::task::yield_now().await;
            }
            fit(&examples, opts.epochs)?
        }
    };
    config["tts_model_type"] = json!("custom_voice");
    ensure!(
        config["talker_config"].is_object(),
        "missing Qwen talker configuration"
    );
    let id = name.to_ascii_lowercase();
    config["talker_config"]["spk_id"] = json!({&id:weights::SLOT});
    config["talker_config"]["spk_is_dialect"] = json!({&id:false});
    fs::write(
        output.join(checkpoint_file("config")),
        serde_json::to_vec(&config)?,
    )?;
    weights.save(&output.join(checkpoint_file("weights")), &speaker)?;
    private_dir(&output.join("speech_tokenizer"))?;
    for file in checkpoint_files() {
        if file != checkpoint_file("config") && file != checkpoint_file("weights") {
            fs::copy(base.join(file), output.join(file))?;
        }
        fs::set_permissions(output.join(file), fs::Permissions::from_mode(0o600))?;
    }
    let mut manifest = json!({"model": MODEL, "voice":name, "method":"speaker_embedding","epochs":opts.epochs, "clips":count});
    if method == Method::Full {
        let device = opts.train_device.as_deref().unwrap_or("cpu");
        let job = Job {
            weights: output.join(checkpoint_file("weights")),
            codec: output.join(checkpoint_file("codec")),
            vocab: output.join(checkpoint_file("vocab")),
            merges: output.join(checkpoint_file("merges")),
            result: output.join(&crate::catalog::BUILTIN.training_result),
            examples: clips,
            epochs: opts.epochs,
            learning_rate,
            cuda: device == "cuda",
            speaker_slot: weights::SLOT,
        };
        let trainer = opts.trainer.unwrap_or_else(|| "kirika-qwen-train".into());
        let report = fine_tune(&trainer, &job).await?;
        manifest["method"] = json!("full");
        manifest["device"] = json!(device);
        manifest["learning_rate"] = json!(learning_rate);
        manifest["training"] = json!(report);
    }
    checkpoint(&output, &name)?;
    fs::write(
        stage.path().join("manifest.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    fs::set_permissions(
        stage.path().join("manifest.json"),
        fs::Permissions::from_mode(0o600),
    )?;
    renameat_with(CWD, stage.path(), CWD, &dest, RenameFlags::NOREPLACE)?;
    setup::written(&dest, setup::Kind::Voice, true);
    println!("{manifest}");
    Ok(())
}

async fn fine_tune(trainer: &Path, job: &Job) -> Result<Report> {
    let mut input = tempfile::tempfile()?;
    serde_json::to_writer(&input, job)?;
    input.rewind()?;
    let result = process::child(trainer)
        .stdin(input)
        .stderr(Stdio::inherit())
        .stdout(Stdio::piped())
        .spawn()
        .context("start kirika-qwen-train. Build trainer/Cargo.toml and pass --trainer PATH")?
        .wait_with_output()
        .await
        .context("wait for kirika-qwen-train")?;
    ensure!(
        result.status.success(),
        "supervised training failed ({})",
        result.status
    );
    let report: Report =
        serde_json::from_slice(&result.stdout).context("invalid trainer report")?;
    ensure!(
        report.steps == job.epochs as u64 * job.examples.len() as u64,
        "incomplete training run"
    );
    regular(&job.result)?;
    weights::Weights::open(&job.weights)?.verify_update(&job.result)?;
    fs::set_permissions(&job.result, fs::Permissions::from_mode(0o600))?;
    fs::rename(&job.result, &job.weights)?;
    Ok(report)
}

pub async fn export(opts: Export) -> Result<()> {
    let name = opts.target.name;
    let parent = voices::installed(&name)?.join("trained");
    directory(&parent).context("run kirika voices train first")?;
    let root = parent.join(opts.target.method.directory());
    directory(&root)?;
    let input = root.join("checkpoint");
    checkpoint(&input, &name)?;
    let filename = &crate::catalog::BUILTIN.exports[&opts.quant];
    let dest = root.join(filename);
    new_path(&dest)?;
    let stage = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(&root)?;
    let output = stage.path().join(filename);
    let converter = match opts.converter {
        Some(path) => path,
        None => {
            let managed =
                xdg("XDG_DATA_HOME", ".local/share")?.join("engines/vulkan/audiocpp_gguf");
            if managed.try_exists()? {
                managed
            } else {
                "audiocpp_gguf".into()
            }
        }
    };
    let status = process::child(&converter)
        .args(["--family", "qwen3_tts", "--root"])
        .arg(&input)
        .arg("--input")
        .arg(format!(
            "model_weights={}",
            input.join(checkpoint_file("weights")).display()
        ))
        .arg("--input")
        .arg(format!(
            "speech_tokenizer_weights={}",
            input.join(checkpoint_file("codec")).display()
        ))
        .args(["--type", &opts.quant, "--output"])
        .arg(&output)
        .stdin(Stdio::null())
        .stdout(Stdio::from(std::io::stderr()))
        .status()
        .await
        .context("start audiocpp_gguf with --converter PATH")?;
    ensure!(status.success(), "GGUF conversion failed ({status})");
    regular(&output)?;
    ensure!(
        Family::detect(&output)? == Family::Qwen,
        "converter did not produce a tagged Qwen GGUF"
    );
    fs::set_permissions(&output, fs::Permissions::from_mode(0o600))?;
    renameat_with(CWD, &output, CWD, &dest, RenameFlags::NOREPLACE)?;
    setup::written(&dest, setup::Kind::Voice, true);
    if opts.register {
        crate::registry::register_export(&name,&dest,opts.alias)
            .with_context(||format!("exported {} but registration failed. Use kirika models add ID --model {:?} --speaker {name} --trained",dest.display(),dest))?;
    }
    println!("{}", json!({"model":dest,"speaker":name}));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ndarray::array;

    #[test]
    fn fitting_preserves_one_clip_and_downweights_outliers() -> Result<()> {
        let clean = array![0.25, -0.5];
        assert_eq!(fit(std::slice::from_ref(&clean), 3)?, clean);
        let clips = [clean.clone(), clean, array![12.25, -0.5]];
        let fitted = fit(&clips, 3)?;
        assert!((0.25..1.).contains(&fitted[0]));
        assert!((fitted[1] + 0.5).abs() < 1e-6);
        assert!(fit(&[], 1).is_err());
        assert!(fit(&[array![f32::NAN]], 1).is_err());
        assert!(fit(&[array![1.], array![1., 2.]], 1).is_err());
        Ok(())
    }

    #[test]
    fn dataset_requires_local_clips_and_valid_transcripts() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("dataset");
        fs::create_dir(&dir)?;
        let clip = dir.join("0001.wav");
        fs::write(&clip, b"sample")?;
        std::os::unix::fs::symlink(&clip, dir.join("0002.wav"))?;
        let read = |audio: &str, text: &str| {
            let row = json!({"audio":audio,"text":text,"ref_audio":"../reference.wav"});
            fs::write(dir.join("train.jsonl"), row.to_string())?;
            dataset(&dir)
        };
        let rows = read("0001.wav", "テスト")?;
        assert_eq!(rows[0].audio, clip);
        assert_eq!(rows[0].text, "テスト");
        for name in ["../dataset/0001.wav", "0002.wav", "0003.wav"] {
            assert!(read(name, "Test").is_err());
        }
        assert!(read("0001.wav", " ").is_err());
        Ok(())
    }
}
