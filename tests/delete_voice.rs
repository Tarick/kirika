#![cfg(feature = "server")]

use anyhow::{Result, ensure};
use std::{
    fs,
    os::unix::fs::symlink,
    path::Path,
    process::{Command, Output},
};

fn delete(home: &Path, args: &[&str]) -> Result<Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_kirika"))
        .env_clear()
        .arg("--home")
        .arg(home)
        .args(["voices", "delete"])
        .args(args)
        .output()?)
}

fn success(home: &Path, args: &[&str]) -> Result<String> {
    let out = delete(home, args)?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
fn deletion_requires_confirmation_and_frees_only_the_selected_name() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let home = tmp.path();
    let voice = home.join("voices/Demo");
    let other = home.join("voices/Demo2");
    fs::create_dir_all(&other)?;
    fs::write(other.join("reference.txt"), "keep")?;
    fs::write(home.join("source.wav"), "original")?;
    for file in [
        "reference.wav",
        "reference.txt",
        "voice.toml",
        "metadata.json",
        "emotions/sad/reference.wav",
        "emotions/sad/reference.txt",
        "emotions/sad/voice.toml",
        "dataset/0001.wav",
        "dataset/train.jsonl",
        "trained/qwen3-tts-0.6b-full/checkpoint/speech_tokenizer/config.json",
        "trained/qwen3-tts-0.6b-full/model-q4_k.gguf",
    ] {
        let path = voice.join(file);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, "incomplete or edited")?;
    }
    let preview = success(home, &["Demo", "--dry-run"])?;
    assert!(preview.contains("11 files") && preview.contains("voices/Demo"));
    assert!(!home.join("config").exists());
    for args in [&["Demo"][..], &["demo", "--yes"], &["../Demo", "--yes"]] {
        assert!(!delete(home, args)?.status.success());
    }
    let lock = fs::File::open(home.join("config/worker.lock"))?;
    lock.try_lock()?;
    let blocked = delete(home, &["Demo", "--yes"])?;
    assert!(String::from_utf8(blocked.stderr)?.contains("worker lock"));
    assert!(voice.join("reference.wav").is_file());
    drop(lock);
    success(home, &["Demo", "--yes"])?;
    assert!(!voice.exists());
    assert_eq!(fs::read_to_string(other.join("reference.txt"))?, "keep");
    assert_eq!(fs::read_to_string(home.join("source.wav"))?, "original");
    assert!(!delete(home, &["Demo", "--yes"])?.status.success());
    fs::create_dir(voice)?;
    Ok(())
}

#[test]
fn retraining_preserves_the_dataset_and_protects_the_configured_model() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let home = tmp.path();
    let voice = home.join("voices/Demo");
    let full = voice.join("trained/qwen3-tts-0.6b-full");
    let embedding = voice.join("trained/qwen3-tts-0.6b");
    for dir in [&full, &embedding] {
        fs::create_dir_all(dir.join("checkpoint"))?;
        fs::write(dir.join("checkpoint/model.safetensors"), "weights")?;
        fs::write(dir.join("manifest.json"), "{}")?;
        fs::write(dir.join("model-q8_0.gguf"), "export")?;
    }
    fs::create_dir_all(voice.join("dataset"))?;
    fs::write(voice.join("dataset/train.jsonl"), "corrected")?;
    fs::write(voice.join("reference.txt"), "unfinished")?;
    fs::create_dir(home.join("config"))?;
    let config = home.join("config/config.toml");
    let base = format!("model_family = 'higgs'\nmodel = '/base.gguf'\nvoice_dir = {voice:?}\n");
    fs::write(&config, &base)?;
    let blocked = delete(home, &["Demo", "--yes"])?;
    assert!(String::from_utf8(blocked.stderr)?.contains("default voice"));
    success(home, &["Demo", "--trained-only", "--method", "full", "-y"])?;
    assert!(!full.exists() && embedding.join("model-q8_0.gguf").is_file());
    let alias = home.join("alias.gguf");
    symlink(embedding.join("model-q8_0.gguf"), &alias)?;
    fs::write(
        &config,
        format!(
            "model_family = 'qwen3-tts'\nqwen_speaker = 'Demo'\nmodel = {alias:?}\nvoice_dir = {voice:?}\n"
        ),
    )?;
    for args in [&["Demo", "--yes"][..], &["Demo", "--trained-only", "--yes"]] {
        let blocked = delete(home, args)?;
        assert!(String::from_utf8(blocked.stderr)?.contains("configured model"));
        assert!(alias.is_file());
    }
    fs::write(
        &config,
        format!(
            "{base}[[models]]\nid='extra'\nfamily='qwen3-tts'\npath={alias:?}\nspeaker='Demo'\n"
        ),
    )?;
    let blocked = delete(home, &["Demo", "--trained-only", "--yes"])?;
    assert!(
        !blocked.status.success()
            && String::from_utf8(blocked.stderr)?.contains("models remove extra")
    );
    assert!(alias.is_file());
    fs::write(&config, &base)?;
    success(home, &["Demo", "--trained-only", "--yes"])?;
    assert!(!voice.join("trained").exists());
    assert_eq!(
        fs::read_to_string(voice.join("dataset/train.jsonl"))?,
        "corrected"
    );
    assert_eq!(
        fs::read_to_string(voice.join("reference.txt"))?,
        "unfinished"
    );
    assert_eq!(fs::read_to_string(config)?, base);
    Ok(())
}

#[test]
fn unexpected_files_and_links_block_the_entire_deletion() -> Result<()> {
    for unexpected in ["notes", "link", "hardlink", "voice", "library"] {
        let tmp = tempfile::tempdir()?;
        let home = tmp.path();
        let library = home.join("voices");
        let voice = library.join("Demo");
        fs::create_dir_all(&voice)?;
        fs::write(voice.join("reference.txt"), "keep")?;
        let outside = home.join("original.wav");
        fs::write(&outside, "original")?;
        match unexpected {
            "notes" => fs::write(voice.join("notes"), "personal")?,
            "link" => symlink(home, voice.join("dataset"))?,
            "hardlink" => fs::hard_link(&outside, voice.join("reference.wav"))?,
            _ => {
                let dir = if unexpected == "voice" {
                    &voice
                } else {
                    &library
                };
                fs::rename(dir, home.join("external"))?;
                symlink(home.join("external"), dir)?;
            }
        }
        assert!(
            !delete(home, &["Demo", "--yes"])?.status.success(),
            "{unexpected}"
        );
        assert_eq!(fs::read_to_string(voice.join("reference.txt"))?, "keep");
        assert_eq!(fs::read_to_string(outside)?, "original");
    }
    Ok(())
}
