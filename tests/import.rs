#![cfg(feature = "server")]

use anyhow::Result;
use serde_json::Value;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};

fn import(root: &Path, name: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_kirika"));
    command
        .env_remove("KIRIKA_HOME")
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_DATA_HOME", root)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .args(["import-voice", "--name", name, "--source"])
        .arg(root.join("media"));
    command
}

#[test]
fn invalid_imports_require_no_gpu_and_preserve_the_library() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let library = root.join("kirika/voices");
    fs::create_dir_all(library.join("existing"))?;
    fs::create_dir(root.join("media"))?;
    symlink(root.join("missing"), library.join("link"))?;
    for (name, message) in [
        ("../escape", "ASCII"),
        ("existing", "refusing to overwrite"),
        ("link", "refusing to overwrite"),
        ("new", "setup-import.sh"),
    ] {
        let result = import(root, name).output()?;
        assert!(!result.status.success());
        assert!(String::from_utf8(result.stderr)?.contains(message));
    }
    let lock = fs::File::open(root.join("config/kirika/worker.lock"))?;
    lock.try_lock()?;
    let result = import(root, "new").output()?;
    assert!(String::from_utf8(result.stderr)?.contains("worker lock"));
    assert_eq!(fs::read_dir(library)?.count(), 2);
    Ok(())
}

#[test]
#[ignore = "needs setup-import.sh, FFmpeg with flite and local analysis models"]
fn import_real_media() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let media = root.join("media");
    fs::create_dir_all(media.join("nested"))?;
    let tools = std::env::var_os("KIRIKA_TEST_IMPORT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    PathBuf::from(std::env::var_os("HOME").unwrap()).join(".local/share")
                })
                .join("kirika/import")
        });
    // Expose only the native runtime and models, and only FFmpeg on the child PATH.
    let native = root.join("tools");
    fs::create_dir(&native)?;
    for path in [
        "onnxruntime",
        "tokens.txt",
        "model.int8.onnx",
        "silero-v5.onnx",
    ] {
        symlink(tools.join(path).canonicalize()?, native.join(path))?;
    }
    let bin = root.join("bin");
    fs::create_dir(&bin)?;
    let ffmpeg = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("ffmpeg"))
        .find(|path| path.is_file())
        .expect("ffmpeg on PATH")
        .canonicalize()?;
    symlink(&ffmpeg, bin.join("ffmpeg"))?;
    let run = |name: &str| {
        import(root, name)
            .env("PATH", &bin)
            .arg("--tools-dir")
            .arg(&native)
            .output()
    };
    let library = root.join("kirika/voices");
    fs::write(media.join("bad.mp3"), b"bad")?;
    assert!(!run("bad")?.status.success());
    assert_eq!(fs::read_dir(&library)?.count(), 0);

    // Generate the source locally, including two speech segments with a pause.
    let status = Command::new("ffmpeg").args([
        "-nostdin", "-v", "error", "-f", "lavfi", "-i",
        "flite=text='Good morning. Your build has finished and all twelve tests have passed. Please check the results when you are ready.':voice=slt",
        "-af", "apad=pad_dur=1,aloop=loop=1:size=200000", "-ar", "44100", "-ac", "2",
    ]).arg(media.join("example.WAV")).status()?;
    assert!(status.success());
    // Simulate a decoder that returns a complete usable recording but then
    // reports a corrupt tail. Nothing from this input may be installed.
    let failed = root.join("bad-decoder");
    fs::create_dir(&failed)?;
    let wrapper = failed.join("ffmpeg");
    fs::write(
        &wrapper,
        "#!/bin/sh\n\"$REAL_FFMPEG\" \"$@\" || exit 1\nexit 7\n",
    )?;
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700))?;
    let rejected = import(root, "corrupt")
        .arg("--keep-dataset")
        .env("REAL_FFMPEG", ffmpeg)
        .env("PATH", failed)
        .arg("--tools-dir")
        .arg(&native)
        .output()?;
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("No usable speech"));
    assert_eq!(fs::read_dir(&library)?.count(), 0);
    for file in ["nested/spaces here.flac", "container.mp4", "audio.mp3"] {
        assert!(
            Command::new("ffmpeg")
                .args(["-nostdin", "-v", "error", "-i"])
                .arg(media.join("example.WAV"))
                .arg(media.join(file))
                .status()?
                .success()
        );
    }
    symlink(&media, media.join("loop"))?;
    fs::write(media.join("notes.txt"), "not audio")?;
    let result = run("demo")?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report: Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(report["files"], 5);
    assert_eq!(report["skipped"], 1);
    assert_eq!(report["candidates"], 8);
    assert!(report.get("selected").is_none());
    let voice = library.join("demo");
    assert!(!voice.join("dataset").exists());
    let wav = hound::WavReader::open(voice.join("reference.wav"))?;
    assert_eq!(wav.spec().sample_rate, 24000);
    assert_eq!(wav.spec().channels, 1);
    assert_eq!(wav.spec().bits_per_sample, 16);
    let text = fs::read_to_string(voice.join("reference.txt"))?;
    assert!(text.to_lowercase().contains("morning") && !text.contains("<|"));
    let metadata: Value = serde_json::from_slice(&fs::read(voice.join("metadata.json"))?)?;
    assert!(metadata["selected"][metadata["base"].as_str().unwrap()]["score"].is_number());
    let inspection = Command::new(env!("CARGO_BIN_EXE_kirika"))
        .env("XDG_DATA_HOME", root)
        .args(["inspect-voice", "demo", "--json"])
        .output()?;
    assert!(
        inspection.status.success(),
        "{}",
        String::from_utf8_lossy(&inspection.stderr)
    );
    let inspection: Value = serde_json::from_slice(&inspection.stdout)?;
    assert_eq!(inspection["ok"], true);
    assert_eq!(
        inspection["references"]["base"]["reference"]["transcript"],
        text.trim()
    );
    assert_eq!(inspection["metadata"], metadata);
    for file in ["", "reference.wav", "reference.txt", "metadata.json"] {
        assert_eq!(
            fs::metadata(voice.join(file))?.permissions().mode() & 0o077,
            0
        );
    }
    assert!(!run("demo")?.status.success());
    assert_eq!(fs::read_to_string(voice.join("reference.txt"))?, text);

    // The first audio track is silent. Only the requested second track
    // contains speech. Check the language and stream without pinning ASR scores.
    let tracks = root.join("tracks.mkv");
    let status = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(media.join("example.WAV"))
        .args([
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=24000:cl=mono",
            "-map",
            "1:a",
            "-map",
            "0:a",
            "-shortest",
            "-c:a",
            "pcm_s16le",
        ])
        .arg(&tracks)
        .status()?;
    assert!(status.success());
    let result = Command::new(env!("CARGO_BIN_EXE_kirika"))
        .env_remove("KIRIKA_HOME")
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_DATA_HOME", root)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("PATH", &bin)
        .args(["voices", "import", "second", "--keep-dataset", "--source"])
        .arg(tracks)
        .args(["--audio-stream", "1", "--language", "en", "--tools-dir"])
        .arg(&native)
        .output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let second: Value = serde_json::from_slice(&fs::read(library.join("second/metadata.json"))?)?;
    assert_eq!(second["audio_stream"], 1);
    assert_eq!(second["files"], 1);
    assert_eq!(second["candidates"], 2);
    let dataset = library.join("second/dataset");
    let rows = fs::read_to_string(dataset.join("train.jsonl"))?;
    assert_eq!(rows.lines().count(), 2);
    for (index, row) in rows.lines().enumerate() {
        let row: Value = serde_json::from_str(row)?;
        let file = format!("{:04}.wav", index + 1);
        assert_eq!(row["audio"], file);
        assert_eq!(row["ref_audio"], "../reference.wav");
        assert!(
            row["text"]
                .as_str()
                .unwrap()
                .to_lowercase()
                .contains("morning")
        );
        let audio = dataset.join(file);
        assert_eq!(fs::metadata(&audio)?.permissions().mode() & 0o077, 0);
        assert_eq!(hound::WavReader::open(audio)?.spec().sample_rate, 24000);
    }
    assert_eq!(
        second["selected"][second["base"].as_str().unwrap()]["language"],
        "en"
    );
    Ok(())
}
