#![cfg(feature = "server")]

use anyhow::{Result, ensure};
use serde_json::Value;
use std::{env, fs, path::Path, process::Command};

fn recording(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir.join("dataset"))?;
    let mut wav = hound::WavWriter::create(
        dir.join("reference.wav"),
        hound::WavSpec {
            channels: 1,
            sample_rate: 24_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )?;
    for i in 0..24_000 {
        wav.write_sample((4000. * (i as f32 * 0.11).sin()) as i16)?;
    }
    wav.finalize()?;
    fs::write(dir.join("reference.txt"), "Test")?;
    fs::copy(dir.join("reference.wav"), dir.join("dataset/0001.wav"))?;
    fs::write(
        dir.join("dataset/train.jsonl"),
        r#"{"audio":"0001.wav","text":"Test","ref_audio":"../reference.wav"}"#,
    )?;
    Ok(())
}

fn command(home: &Path, action: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_kirika"));
    cmd.arg("--home").arg(home).args(["voices", action, "Demo"]);
    cmd
}

#[test]
fn failed_training_keeps_the_reference_and_leaves_no_checkpoint() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let voice = root.join("voices/Demo");
    recording(&voice)?;
    let catalog = Command::new(env!("CARGO_BIN_EXE_kirika"))
        .arg("--home")
        .arg(root)
        .args(["models", "catalog", "--json"])
        .output()?;
    ensure!(catalog.status.success());
    let packages: Value = serde_json::from_slice(&catalog.stdout)?;
    let snapshot = &packages["models"]["qwen-base-bf16"];
    let models = root.join("storage");
    let base = models.join(snapshot["filename"].as_str().unwrap());
    fs::create_dir_all(&base)?;
    fs::write(
        base.join(snapshot["files"]["config"]["filename"].as_str().unwrap()),
        r#"{"tts_model_type":"custom_voice"}"#,
    )?;
    let result = command(root, "train")
        .env("KIRIKA_MODELS_DIR", &models)
        .output()?;
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("expected Qwen3-TTS"));
    assert!(!command(root, "export").output()?.status.success());
    assert!(!voice.join("trained").exists());
    assert_eq!(fs::read_to_string(voice.join("reference.txt"))?, "Test");
    Ok(())
}

#[test]
fn training_rejects_invalid_or_misplaced_supervised_options() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    for args in [
        &["--train-device", "cuda"][..],
        &["--trainer", "/bin/false"],
        &["--method", "full", "--learning-rate", "0"],
        &["--method", "full", "--learning-rate", "NaN"],
        &["--method", "full", "--train-device", "unknown"],
    ] {
        let output = command(tmp.path(), "train").args(args).output()?;
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("No installed voice"));
    }
    Ok(())
}

#[test]
#[ignore = "requires Qwen3 Base, Rust LibTorch trainer, 24 GiB RAM and 5 GB of temporary space"]
fn full_cpu_training_updates_both_transformers_and_keeps_embedding_results() -> Result<()> {
    let base = env::var("KIRIKA_TEST_QWEN_BASE")?;
    let trainer = env::var("KIRIKA_TEST_QWEN_TRAINER")?;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let voice = root.join("voices/Demo");
    recording(&voice)?;
    let embedding = voice.join("trained/qwen3-tts-0.6b");
    fs::create_dir_all(&embedding)?;
    fs::write(embedding.join("manifest.json"), "saved")?;
    let trained = voice.join("trained/qwen3-tts-0.6b-full");
    let mut train = command(root, "train");
    train.args([
        "--method",
        "full",
        "--train-device",
        "cpu",
        "--epochs",
        "2",
        "--base",
        &base,
        "--trainer",
    ]);
    let mut failed = command(root, "train");
    let failed = failed
        .args([
            "--method",
            "full",
            "--base",
            &base,
            "--trainer",
            "/bin/false",
        ])
        .output()?;
    ensure!(!failed.status.success() && !trained.exists());
    let output = train.arg(trainer).output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(report["method"], "full");
    assert_eq!(report["training"]["steps"], 2);
    let losses = &report["training"];
    ensure!(losses["last_loss"].as_f64().unwrap() < losses["first_loss"].as_f64().unwrap());
    // Kirika checks the saved attention projections in both stacks before publication.
    assert!(trained.join("checkpoint/model.safetensors").is_file());
    assert!(!trained.join("checkpoint/trained.safetensors").exists());
    let deleted = command(root, "delete")
        .args(["--trained-only", "--method", "full", "--yes"])
        .output()?;
    ensure!(
        deleted.status.success(),
        "{}",
        String::from_utf8_lossy(&deleted.stderr)
    );
    assert!(!trained.exists() && voice.join("dataset/train.jsonl").is_file());
    assert_eq!(
        fs::read_to_string(embedding.join("manifest.json"))?,
        "saved"
    );
    assert!(!root.join("config/config.toml").exists());
    Ok(())
}

#[test]
#[ignore = "requires a local Qwen3 Base snapshot, audio.cpp converter and 5 GB of temporary space"]
fn trains_and_exports_a_packaged_speaker_without_overwriting_it() -> Result<()> {
    let base = env::var("KIRIKA_TEST_QWEN_BASE")?;
    let converter = env::var("KIRIKA_TEST_QWEN_CONVERTER")?;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let voice = root.join("voices/Demo");
    recording(&voice)?;
    let trained = voice.join("trained/qwen3-tts-0.6b");
    let mut train = command(root, "train");
    train.args(["--base", &base]);
    let output = train.output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let config: Value = serde_json::from_slice(&fs::read(trained.join("checkpoint/config.json"))?)?;
    assert_eq!(config["tts_model_type"], "custom_voice");
    assert_eq!(config["talker_config"]["spk_id"]["demo"], 3000);
    assert!(!train.output()?.status.success());
    let mut export = command(root, "export");
    export.args(["--converter", &converter]);
    let output = export.output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(trained.join("model-q8_0.gguf").is_file());
    assert!(!export.output()?.status.success());
    let deleted = command(root, "delete")
        .args(["--trained-only", "--yes"])
        .output()?;
    ensure!(
        deleted.status.success(),
        "{}",
        String::from_utf8_lossy(&deleted.stderr)
    );
    assert!(!voice.join("trained").exists());
    assert!(train.output()?.status.success());
    assert!(trained.join("checkpoint/model.safetensors").is_file());
    assert!(!root.join("config/config.toml").exists());
    Ok(())
}
