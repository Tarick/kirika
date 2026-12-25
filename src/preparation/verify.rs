//! Compare each expression with the canonical speaker, and optionally test
//! transfer by synthesizing identical words with each delivery.
use super::*;
use crate::{
    import::model::{self, SenseVoice},
    speech::Speech,
    training::SpeakerEncoder,
};
use ndarray::Array1;
use serde::Serialize;

#[derive(Args)]
#[command(mut_group("Inference", |group| group.requires("synthesize")))]
pub struct Verify {
    #[arg(value_parser = speech::voice_name)]
    name: String,
    /// Qwen 0.6B Base snapshot containing the speaker encoder.
    #[arg(long)]
    base: Option<PathBuf>,
    /// Trusted analysis tools installed by scripts/setup-import.sh.
    #[arg(long)]
    tools_dir: Option<PathBuf>,
    /// Compare the configured model's renditions of one neutral sentence.
    #[arg(long, value_name = "TEXT")]
    synthesize: Option<String>,
    #[arg(long, requires="synthesize",value_parser=speech::language_name)]
    language: Option<String>,
    /// Minimum cosine similarity to the original speaker.
    #[arg(long, default_value_t=0.65,value_parser=threshold)]
    min_similarity: f32,
    #[command(flatten, next_help_heading = "Synthesis only")]
    inference: Inference,
}

fn threshold(raw: &str) -> Result<f32> {
    let value = raw.parse()?;
    ensure!(
        (0.0..=1.0).contains(&value),
        "expected a number between zero and one"
    );
    Ok(value)
}

pub(super) struct Verifier {
    encoder: SpeakerEncoder,
    identity: Array1<f32>,
    classifier: SenseVoice,
    minimum: f32,
}

#[derive(Serialize)]
pub(super) struct Scores {
    detected: Option<String>,
    emotion_score: Option<f64>,
    speaker_similarity: f32,
    transcript_similarity: f32,
    clipped_fraction: f32,
    pub passed: bool,
}

fn cosine(a: &Array1<f32>, b: &Array1<f32>) -> Result<f32> {
    let score = a.dot(b) / (a.dot(a) * b.dot(b)).sqrt();
    ensure!(score.is_finite(), "invalid speaker vector");
    Ok(score.clamp(-1., 1.))
}

// Character error rate without punctuation/case differences. Bound work on
// hand-edited transcripts and support languages without word separators.
fn agreement(a: &str, b: &str) -> f32 {
    let normalize = |text: &str| {
        text.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .take(2049)
            .collect::<Vec<_>>()
    };
    let (a, b) = (normalize(a), normalize(b));
    let size = a.len().max(b.len());
    if size == 0 || size > 2048 {
        return 0.;
    }
    let mut row: Vec<_> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let score = (diagonal + usize::from(x != y)).min(1 + row[j].min(row[j + 1]));
            diagonal = row[j + 1];
            row[j + 1] = score;
        }
    }
    1. - row[b.len()] as f32 / size as f32
}

pub(super) fn classifier(tools: Option<&Path>) -> Result<SenseVoice> {
    let default = xdg("XDG_DATA_HOME", ".local/share")?.join("import");
    let (_, classifier) = model::load(tools.unwrap_or(&default), "auto")?;
    Ok(classifier)
}

pub(super) fn design_score(
    classifier: &mut SenseVoice,
    clip: &Clip,
    text: &str,
    language: &str,
) -> Result<Option<f64>> {
    if clip.seconds() < 1. {
        return Ok(None);
    }
    let pcm: Vec<_> = clip
        .pcm
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(i16::from_le_bytes)
        .collect();
    let Some(prediction) = classifier.analyze(&pcm)? else {
        return Ok(None);
    };
    let accuracy = agreement(text, &prediction.text);
    if prediction.emotion != "neutral"
        || prediction.language != language
        || accuracy < 0.75
        || clipping(&pcm) > 0.01
    {
        return Ok(None);
    }
    Ok(Some(
        f64::from(accuracy)
            + prediction.text_score
            + prediction.emotion_score * (1. - prediction.unknown_score),
    ))
}

fn clipping(pcm: &[i16]) -> f32 {
    pcm.iter().filter(|s| s.unsigned_abs() >= 32760).count() as f32 / pcm.len() as f32
}

impl Verifier {
    pub(super) fn new(dir: &Path, base: &Path, tools: Option<&Path>, minimum: f32) -> Result<Self> {
        let encoder = SpeakerEncoder::open(&base.join(crate::catalog::checkpoint_file("weights")))?;
        let identity = encoder.encode(&dir.join("reference.wav"))?;
        let classifier = classifier(tools)?;
        Ok(Self {
            encoder,
            identity,
            classifier,
            minimum,
        })
    }

    pub(super) fn score(&mut self, path: &Path, text: &str, label: &str) -> Result<Scores> {
        let speaker = self.encoder.encode(path)?;
        let speaker_similarity = cosine(&self.identity, &speaker)?;
        let pcm = hound::WavReader::open(path)?
            .samples::<i16>()
            .collect::<hound::Result<Vec<_>>>()?;
        let clipped_fraction = clipping(&pcm);
        let prediction = self.classifier.analyze(&pcm)?;
        let transcript_similarity = prediction.as_ref().map_or(0., |p| agreement(text, &p.text));
        let passed = prediction.as_ref().is_some_and(|p| p.emotion == label)
            && speaker_similarity >= self.minimum
            && transcript_similarity >= 0.75
            && clipped_fraction <= 0.01;
        Ok(Scores {
            emotion_score: prediction.as_ref().map(|p| p.emotion_score),
            detected: prediction.map(|p| p.emotion),
            speaker_similarity,
            transcript_similarity,
            clipped_fraction,
            passed,
        })
    }
}

pub async fn run(opts: Verify) -> Result<()> {
    let dir = voices::installed(&opts.name)?;
    Reference::load(&dir)?;
    let missing = missing(&dir)?;
    let base = match opts.base {
        Some(path) => path,
        None => setup::package_path("qwen-base-bf16")?,
    };
    let mut verifier = Verifier::new(&dir, &base, opts.tools_dir.as_deref(), opts.min_similarity)?;
    let mut results = std::collections::BTreeMap::new();
    let mut passed = missing.is_empty();
    let labels =
        std::iter::once("neutral").chain(EMOTIONS.iter().copied().filter(|l| !missing.contains(l)));
    if let Some(text) = &opts.synthesize {
        validate_text(text)?;
        let mut cfg = Config::load(
            &xdg("XDG_CONFIG_HOME", ".config")?.join("config.toml"),
            &opts.inference,
        )?;
        ensure!(
            cfg.model_family != Family::Kokoro && cfg.qwen_speaker.is_none(),
            "benchmark requires a reference-based model"
        );
        cfg.voice_dir = dir;
        let library = Library::configured(&cfg, true)?;
        let catalog = library.list();
        let runtime = Runtime::resolve(&cfg).await.map_err(worker_error(&cfg))?;
        let worker = Worker::start(&cfg, &runtime, Some(&library))
            .await
            .map_err(worker_error(&cfg))?;
        let tmp = tempfile::tempdir()?;
        for label in labels {
            let tag = script(label, "en")?.0;
            let mut request: Speech = serde_json::from_value(json!({
                "text":text,"language":opts.language,"emotion":(!tag.is_empty()).then_some(tag)
            }))?;
            catalog
                .resolve(&mut request)
                .map_err(|e| anyhow::anyhow!(e.detail()))?;
            let clip = worker
                .render(library.plan(&request, text, true), 42, |_| Ok(()))
                .await
                .map_err(worker_error(&cfg))?;
            let wav = tmp.path().join(format!("{label}.wav"));
            clip.save(&wav)?;
            let scores = verifier.score(&wav, text, label)?;
            passed &= scores.passed;
            results.insert(label, scores);
        }
        worker.stop().await?;
    } else {
        for label in labels {
            let pair = if label == "neutral" {
                dir.clone()
            } else {
                dir.join("emotions").join(label)
            };
            let reference = Reference::load(&pair)?;
            let scores = verifier.score(&reference.voice_ref, &reference.reference_text, label)?;
            passed &= scores.passed;
            results.insert(label, scores);
        }
    }
    println!(
        "{}",
        json!({"voice":opts.name,"synthesized":opts.synthesize.is_some(),"missing_emotions":missing,
        "status":if passed {"verified"} else {"unverified"},"results":results})
    );
    ensure!(
        passed,
        "incomplete coverage or failed acoustic checks, review the scores and preview the references"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn checks_are_bounded_and_independent_of_scale() -> Result<()> {
        assert_eq!(agreement("Good day!", "GOOD DAY"), 1.);
        assert_eq!(agreement("今日は", "今日"), 1. - 1. / 3.);
        assert_eq!(agreement("", ""), 0.);
        assert_eq!(agreement(&"a".repeat(3000), &"a".repeat(3000)), 0.);
        assert!(threshold("NaN").is_err());
        assert!(cosine(&ndarray::array![0.], &ndarray::array![1.]).is_err());
        assert_eq!(
            cosine(&ndarray::array![1., 0.], &ndarray::array![3., 0.])?,
            1.
        );
        Ok(())
    }
}
