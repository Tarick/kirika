//! Offline import runs once under the same library lock as voice creation.
pub(crate) mod model;
mod selection;

use crate::{
    audio::RATE,
    private_dir, process,
    voices::{EMOTIONS, Manifest, Origin, Reference},
    xdg,
};
use anyhow::{Context, Result, ensure};
use clap::Args;
use selection::{Candidate, Segments, Winners};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufWriter, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::io::AsyncReadExt;

const FRAME: usize = 768; // 32 ms at 24 kHz, or 512 samples at 16 kHz.

#[derive(Args)]
#[command(group(clap::ArgGroup::new("generation")
    .args(["fill_missing", "generator", "higgs_model", "verify_base"])
    .multiple(true)))]
#[command(mut_group("Inference", |group| group.requires("generation")))]
pub struct Options {
    #[command(flatten)]
    preparation: crate::preparation::Completion,
    /// Retain all accepted segments and transcripts for offline training.
    #[arg(long)]
    keep_dataset: bool,
    /// Local recording or directory to scan recursively. Repeat for more inputs.
    #[arg(long, required = true, value_name = "PATH")]
    source: Vec<PathBuf>,
    /// Bias transcription toward the recording language.
    #[arg(long, default_value = "auto", value_parser = ["auto", "en", "ja", "zh", "yue", "ko"])]
    language: String,
    /// Directory prepared by scripts/setup-import.sh (default: XDG data directory/kirika/import).
    #[arg(long)]
    tools_dir: Option<PathBuf>,
    /// Zero-based audio stream index within each container.
    #[arg(long, default_value_t = 0)]
    audio_stream: u16,
    #[command(flatten, next_help_heading = "Higgs synthesis only")]
    inference: crate::cli::Inference,
}

// Probe explicitly supplied regular files regardless of extension.
const MEDIA: &str = "
    wav wave w64 rf64 aif aiff aifc caf au snd flac alac mp2 mp3 mpa mpga m4a m4b m4r
    aac ac3 eac3 dts opus ogg oga ogv spx vorbis wma amr awb ape wv mka mpc weba
    mp4 m4v mov qt mkv webm avi mpg mpeg vob ts mts m2ts m2t mxf flv f4v
    3gp 3g2 asf wmv rm rmvb ra";

fn recordings(sources: Vec<PathBuf>) -> (BTreeSet<PathBuf>, usize) {
    let mut paths = BTreeSet::new();
    let mut unreadable = BTreeSet::new();
    let mut skip = |path: &Path, error: std::io::Error| {
        if unreadable.insert(path.to_owned()) {
            eprintln!("  Skipped {path:?}: {error}");
        }
    };
    let mut pending: Vec<_> = sources.into_iter().map(|p| (p, true)).collect();
    while let Some((path, explicit)) = pending.pop() {
        let metadata = match path.symlink_metadata() {
            Ok(metadata) => metadata,
            Err(error) => {
                skip(&path, error);
                continue;
            }
        };
        if metadata.is_dir() {
            let entries = match fs::read_dir(&path) {
                Ok(entries) => entries,
                Err(error) => {
                    skip(&path, error);
                    continue;
                }
            };
            for entry in entries {
                match entry {
                    Ok(entry) if !entry.file_name().as_encoded_bytes().starts_with(b".") => {
                        pending.push((entry.path(), false))
                    }
                    Ok(_) => (),
                    Err(error) => skip(&path, error),
                }
            }
        } else if metadata.is_file()
            && (explicit
                || path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| {
                        MEDIA
                            .split_whitespace()
                            .any(|m| ext.eq_ignore_ascii_case(m))
                    }))
        {
            paths.insert(path);
        }
    }
    (paths, unreadable.len())
}

async fn analyze_file(
    path: &Path,
    stream: u16,
    vad: &mut ort::session::Session,
    model: &mut model::SenseVoice,
    mut dataset: Option<&mut SourceClips>,
) -> Result<Winners> {
    let mut decoder = process::child("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-protocol_whitelist",
            "file",
            "-i",
        ])
        .arg(std::path::absolute(path)?)
        .args([
            "-map",
            &format!("0:a:{stream}"),
            "-vn",
            "-sn",
            "-dn",
            "-ac",
            "1",
            "-ar",
            &RATE.to_string(),
            "-f",
            "s16le",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("kirika voices import requires ffmpeg on PATH")?;
    let mut audio = decoder.stdout.take().context("open FFmpeg audio pipe")?;
    let mut detector = model::Detector::new();
    let mut segments = Segments::default();
    let mut winners = Winners::default();
    let mut consider = |segment: selection::Segment| -> Result<()> {
        if let Some(clip) = segment.candidate(path, |pcm| model.analyze(pcm))? {
            if let Some(dataset) = &mut dataset {
                dataset.push(&clip)?;
            }
            winners.consider(clip);
        }
        Ok(())
    };

    // Keep resampler boundaries independent of FFmpeg's pipe write sizes.
    let mut block = vec![0; FRAME * 2 * 256];
    loop {
        let mut used = 0;
        while used < block.len() {
            let read = audio.read(&mut block[used..]).await?;
            if read == 0 {
                break;
            }
            used += read;
        }
        if used == 0 {
            break;
        }
        if !used.is_multiple_of(2) {
            eprintln!("  Skipped: incomplete PCM sample");
            return Ok(Winners::default());
        }
        let pcm: Vec<_> = block[..used]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| i16::from_le_bytes(*pair))
            .collect();
        let probabilities = detector.probabilities(vad, &pcm)?;
        for (frame, prob) in pcm.chunks(FRAME).zip(probabilities) {
            if let Some(segment) = segments.push(frame, prob) {
                consider(segment)?;
            }
        }
        tokio::task::yield_now().await;
    }
    // Discard even valid earlier clips if the decoder failed near EOF.
    if !decoder.wait().await?.success() {
        eprintln!("  Skipped: decode failed or audio stream missing");
        return Ok(Winners::default());
    }
    if let Some(segment) = segments.finish() {
        consider(segment)?;
    }
    if winners.count == 0 {
        eprintln!("  Skipped: no usable speech");
    }
    Ok(winners)
}

fn private_file(path: &Path) -> Result<fs::File> {
    fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("create {}", path.display()))
}

// Stage each recording separately. FFmpeg can fail after delivering usable
// audio, so publish its clips only once the entire recording has decoded.
struct SourceClips {
    dir: tempfile::TempDir,
    texts: Vec<String>,
}

impl SourceClips {
    fn new(parent: &Path) -> Result<Self> {
        Ok(Self {
            dir: tempfile::tempdir_in(parent)?,
            texts: Vec::new(),
        })
    }

    fn push(&mut self, clip: &Candidate) -> Result<()> {
        crate::validate_text(&clip.text)?;
        write_wav(&self.dir.path().join(self.texts.len().to_string()), clip)?;
        self.texts.push(clip.text.clone());
        Ok(())
    }

    fn publish(self, dataset: &Path, manifest: &mut fs::File, offset: usize) -> Result<()> {
        for (index, text) in self.texts.into_iter().enumerate() {
            let audio = format!("{:04}.wav", offset + index + 1);
            fs::rename(
                self.dir.path().join(index.to_string()),
                dataset.join(&audio),
            )?;
            writeln!(
                manifest,
                "{}",
                json!({"audio":audio, "text":text, "ref_audio":"../reference.wav"})
            )?;
        }
        Ok(())
    }
}

fn write_wav(path: &Path, clip: &Candidate) -> Result<()> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut wav = hound::WavWriter::new(BufWriter::new(private_file(path)?), spec)?;
    for sample in &clip.pcm {
        wav.write_sample(*sample)?;
    }
    wav.finalize()?;
    Ok(())
}

fn write_pair(dir: &Path, clip: &Candidate) -> Result<()> {
    private_dir(dir)?;
    write_wav(&dir.join("reference.wav"), clip)?;
    writeln!(private_file(&dir.join("reference.txt"))?, "{}", clip.text)?;
    Manifest::write(
        dir,
        &clip.info.language,
        &clip.info.emotion,
        Origin::Recording,
    )?;
    Reference::load(dir).context("validate imported voice reference")?;
    Ok(())
}

pub(crate) fn tools_installed(tools: &Path) -> bool {
    let assets = &crate::catalog::BUILTIN.import;
    [
        model::RUNTIME,
        &assets["recognizer"],
        &assets["tokens"],
        &assets["vad"],
    ]
    .iter()
    .all(|file| tools.join(file).is_file())
}

pub async fn run(name: String, opts: Options) -> Result<()> {
    let data = xdg("XDG_DATA_HOME", ".local/share")?;
    let root = data.join("voices");
    let dest = root.join(&name);
    ensure!(
        matches!(dest.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound),
        "refusing to overwrite voice {}",
        name
    );
    for source in &opts.source {
        let meta = source
            .symlink_metadata()
            .with_context(|| format!("open source {}", source.display()))?;
        ensure!(
            meta.is_file() || meta.is_dir(),
            "expected a regular file or directory: {}",
            source.display()
        );
    }
    let tools = opts.tools_dir.unwrap_or_else(|| data.join("import"));
    ensure!(
        tools_installed(&tools),
        "missing native voice analysis tools in {}. Run scripts/setup-import.sh or specify --tools-dir",
        tools.display()
    );
    private_dir(&root)?;
    let (paths, mut skipped) = recordings(opts.source);
    let files = paths.len();
    ensure!(
        files > 0,
        "No recordings found. Pass a media file or directory with --source."
    );
    let (mut vad, mut model) = model::load(&tools, &opts.language)?;
    let staging = tempfile::Builder::new()
        .prefix(".import-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(&root)?;
    let dir = staging.path();
    let dataset = dir.join("dataset");
    let mut manifest = if opts.keep_dataset {
        private_dir(&dataset)?;
        Some(private_file(&dataset.join("train.jsonl"))?)
    } else {
        None
    };
    let mut best = Winners::default();
    for (index, path) in paths.into_iter().enumerate() {
        eprintln!("[{}/{files}] {path:?}", index + 1);
        let mut clips = opts
            .keep_dataset
            .then(|| SourceClips::new(dir))
            .transpose()?;
        let result = analyze_file(
            &path,
            opts.audio_stream,
            &mut vad,
            &mut model,
            clips.as_mut(),
        )
        .await
        .with_context(|| format!("analyze {path:?}"))?;
        if result.count == 0 {
            skipped += 1;
        } else if let (Some(clips), Some(file)) = (clips, &mut manifest) {
            clips.publish(&dataset, file, best.count)?;
        }
        best.merge(result);
    }
    let base = best.base().context("No usable speech. Check --audio-stream and supply clear, single-speaker recordings of at least 1 second.")?;
    write_pair(dir, base)?;
    let mut variants = Vec::new();
    for &label in EMOTIONS {
        if let Some(clip) = best.clips.iter().find(|c| c.info.emotion == label) {
            write_pair(&dir.join("emotions").join(label), clip)?;
            variants.push(label);
        }
    }
    let selected: BTreeMap<_, _> = best
        .clips
        .iter()
        .filter(|clip| clip.info.emotion != "unknown" || base.info.emotion == "unknown")
        .map(|clip| (&clip.info.emotion, &clip.info))
        .collect();
    let mut report = json!({
        "files": files, "skipped": skipped, "candidates": best.count, "base": base.info.emotion
    });
    if opts.keep_dataset {
        report["dataset"] = "dataset/train.jsonl".into();
    }
    let mut metadata = report.clone();
    metadata["audio_stream"] = opts.audio_stream.into();
    metadata["selected"] = serde_json::to_value(selected)?;
    writeln!(
        private_file(&dir.join("metadata.json"))?,
        "{}",
        serde_json::to_string_pretty(&metadata)?
    )?;
    let language = if opts.language == "auto" {
        &base.info.language
    } else {
        &opts.language
    };
    drop(model);
    drop(vad);
    let generated = opts
        .preparation
        .finish(
            dir,
            language,
            &crate::preparation::RuntimeOptions::for_import(tools, opts.inference),
        )
        .await?;
    variants.extend(generated);
    report["voice"] = name.into();
    report["variants"] = serde_json::to_value(variants)?;
    crate::setup::install_import(dir, &dest)?;
    println!("{report}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn recursive_scan_continues_after_errors_and_deduplicates_inputs() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let valid = root.join("nested");
        fs::create_dir(&valid)?;
        let wav = valid.join("recording.WAV");
        let explicit = root.join("unknown.ext");
        for file in [
            &wav,
            &explicit,
            &root.join(".hidden.wav"),
            &root.join("notes.txt"),
        ] {
            fs::write(file, [])?;
        }
        symlink(&wav, root.join("link.wav"))?;
        symlink(root, valid.join("loop"))?;
        let blocked = root.join("blocked");
        fs::create_dir(&blocked)?;
        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o000))?;
        // A privileged test runner can still read a mode-000 directory.
        let denied = usize::from(fs::read_dir(&blocked).is_err());
        let missing = root.join("disappeared");
        let (files, skipped) = recordings(vec![
            root.into(),
            valid,
            explicit.clone(),
            missing.clone(),
            missing,
        ]);
        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o700))?;
        assert_eq!(files, BTreeSet::from([wav, explicit]));
        assert_eq!(skipped, 1 + denied);
        Ok(())
    }
}
