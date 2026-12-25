//! Desktop-only creation. The designer and generator run sequentially and
//! never replace the configured speech model or default voice.
pub mod verify;
use crate::{
    Config, Family, Mode, Runtime, Worker,
    audio::Clip,
    cli::Inference,
    private_dir, setup, speech, validate_text,
    voices::{self, EMOTIONS, Library, Manifest, Origin, Plan, Reference},
    xdg,
};
use anyhow::{Context, Result, bail, ensure};
use clap::{Args, ValueEnum};
use serde_json::json;
use std::{
    fs,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

#[derive(Args)]
pub(crate) struct RuntimeOptions {
    /// Trusted SenseVoice tools for candidate selection and verification.
    #[arg(long)]
    tools_dir: Option<PathBuf>,
    #[command(flatten)]
    inference: Inference,
    /// Override the configured audio.cpp server executable.
    #[arg(long)]
    engine: Option<PathBuf>,
    #[arg(long, default_value_t = 42)]
    seed: u32,
}

impl RuntimeOptions {
    pub fn for_import(tools: PathBuf, inference: Inference) -> Self {
        Self {
            inference,
            engine: None,
            seed: 42,
            tools_dir: Some(tools),
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum Designer {
    Higgs,
    #[value(name = "qwen-voicedesign")]
    Qwen,
}

#[derive(Args)]
pub struct Create {
    #[arg(value_parser = speech::voice_name)]
    name: String,
    /// Try several seeds and select the clearest neutral reading using SenseVoice.
    #[arg(long,default_value_t=1,value_parser=clap::value_parser!(u8).range(1..=10))]
    candidates: u8,
    /// Speaker identity and normal delivery. Required for Qwen, unsupported by Higgs.
    #[arg(
        long,
        required_unless_present = "designer",
        required_if_eq("designer", "qwen-voicedesign")
    )]
    description: Option<String>,
    /// Use Higgs for a random speaker or Qwen VoiceDesign for a description.
    #[arg(long, value_enum, default_value = "qwen-voicedesign")]
    designer: Designer,
    /// Local GGUF for the selected designer.
    #[arg(long, value_name = "GGUF")]
    model: Option<PathBuf>,
    #[arg(long, default_value="en", value_parser=["en","ja","zh","ko"])]
    language: String,
    #[command(flatten)]
    runtime: RuntimeOptions,
    #[command(flatten)]
    completion: Completion,
}

#[derive(Args)]
pub struct Enrich {
    #[arg(value_parser = speech::voice_name)]
    name: String,
    /// Language of generated samples. Defaults to the reference language.
    #[arg(long, value_parser=["en","ja","zh","ko"])]
    language: Option<String>,
    #[command(flatten)]
    generation: Generation,
    /// Fill every missing expression (the default).
    #[arg(long, conflicts_with = "emotions")]
    missing_emotions: bool,
    /// Generate all missing expressions, or a comma-separated subset.
    #[arg(long, value_delimiter=',', default_value="all", value_parser=clap::builder::PossibleValuesParser::new(std::iter::once("all").chain(EMOTIONS.iter().copied())))]
    emotions: Vec<String>,
    #[command(flatten)]
    runtime: RuntimeOptions,
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Coverage {
    Available,
    All,
}

#[derive(Args)]
pub struct Completion {
    /// Defaults to all for Qwen VoiceDesign and available for Higgs and imports.
    #[arg(long, value_enum)]
    emotions: Option<Coverage>,
    /// Use Higgs to generate missing expressions before installation.
    #[arg(long)]
    fill_missing: bool,
    #[command(flatten)]
    generation: Generation,
}

#[derive(Args)]
struct Generation {
    /// Generator for missing expressions.
    #[arg(long, value_parser=["higgs"])]
    generator: Option<String>,
    /// Local Higgs GGUF for generation, if different from the configured model.
    #[arg(long)]
    higgs_model: Option<PathBuf>,
    /// Check generated candidates against this Qwen 0.6B Base snapshot and SenseVoice.
    #[arg(long, value_name = "DIR")]
    verify_base: Option<PathBuf>,
    /// Maximum seeds to try per expression when using --verify-base.
    #[arg(long, requires="verify_base", value_parser=clap::value_parser!(u8).range(1..=10))]
    attempts: Option<u8>,
}

impl Completion {
    fn generation_requested(&self) -> bool {
        self.fill_missing
            || self.generation.higgs_model.is_some()
            || self.generation.generator.is_some()
            || self.generation.verify_base.is_some()
    }

    pub async fn finish(
        &self,
        dir: &Path,
        language: &str,
        opts: &RuntimeOptions,
    ) -> Result<Vec<&'static str>> {
        let labels = missing(dir)?;
        if !self.generation_requested() {
            ensure!(
                self.emotions != Some(Coverage::All) || labels.is_empty(),
                "missing expressions: {}. Supply recordings or use --fill-missing with Higgs",
                labels.join(", ")
            );
            return Ok(vec![]);
        }
        if !labels.is_empty() {
            self.generation
                .generate(dir, &dir.join("emotions"), &labels, language, opts)
                .await?;
        }
        Ok(labels)
    }
}

fn missing(dir: &Path) -> Result<Vec<&'static str>> {
    let emotions = dir.join("emotions");
    ensure!(
        setup::absent(&emotions)? || emotions.symlink_metadata()?.is_dir(),
        "unsafe emotions directory"
    );
    let mut missing = Vec::new();
    for &label in EMOTIONS {
        let path = emotions.join(label);
        if setup::absent(&path)? {
            missing.push(label);
        } else {
            ensure!(
                path.symlink_metadata()?.is_dir(),
                "invalid {label} directory"
            );
            Reference::load(&path)
                .with_context(|| format!("invalid {label} reference, refusing to replace it"))?;
        }
    }
    Ok(missing)
}

fn configuration(
    family: Family,
    path: Option<&Path>,
    inference: &Inference,
    engine: Option<&Path>,
) -> Result<Config> {
    let file = xdg("XDG_CONFIG_HOME", ".config")?.join("config.toml");
    let mut cfg = Config::read(&file, inference, true)?;
    if let Some(file) = path {
        cfg.model = file
            .canonicalize()
            .with_context(|| format!("resolve {}", file.display()))?;
    } else if cfg.model_family != family || !cfg.model.is_file() {
        let mut registered = cfg.models.iter().filter(|m| m.family == family);
        cfg.model = match (registered.next(), registered.next()) {
            (Some(m), None) => m.path.clone(),
            (Some(_), Some(_)) => {
                bail!("multiple Higgs models registered, supply --higgs-model PATH")
            }
            _ => setup::package_path("higgs")?,
        };
        ensure!(
            cfg.model.is_file(),
            "supply --higgs-model PATH or configure a Higgs model"
        );
    }
    if let Some(engine) = engine {
        cfg.engine = Some(std::path::absolute(engine)?);
        cfg.cuda_engine = None;
        cfg.vulkan_engine = None;
    }
    cfg.model_family = family;
    cfg.qwen_speaker = None;
    cfg.speaker_instructions = false;
    cfg.languages.clear();
    cfg.validate()?;
    Ok(cfg)
}

// Only attach the retry hint to worker errors. Analysis, verification and
// publishing can fail independently of the selected device.
fn worker_error(cfg: &Config) -> impl Fn(anyhow::Error) -> anyhow::Error {
    |error| match cfg
        .backend
        .effective(cfg.model_family, cfg.device.as_deref())
    {
        Ok(Mode::Cpu) | Err(_) => error,
        Ok(_) => {
            error.context("GPU speech worker failed. Retry with --backend cpu and omit --device")
        }
    }
}

fn save(
    dir: &Path,
    clip: &Clip,
    text: &str,
    language: &str,
    emotion: &str,
    origin: Origin,
) -> Result<()> {
    private_dir(dir)?;
    let wav = dir.join("reference.wav");
    clip.save(&wav)?;
    fs::set_permissions(&wav, fs::Permissions::from_mode(0o600))?;
    let mut file = fs::File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(dir.join("reference.txt"))?;
    writeln!(file, "{text}")?;
    Manifest::write(dir, language, emotion, origin)?;
    Reference::load(dir)?;
    Ok(())
}

struct Base<'a> {
    language: &'a str,
    description: Option<String>,
    seed: u32,
    candidates: u8,
    tools_dir: Option<&'a Path>,
}

async fn render_base(dir: &Path, cfg: &Config, runtime: &Runtime, base: Base<'_>) -> Result<()> {
    let text = script("neutral", base.language)?.1;
    let mut classifier = if base.candidates > 1 {
        Some(verify::classifier(base.tools_dir)?)
    } else {
        None
    };
    let worker = Worker::start(cfg, runtime, None)
        .await
        .map_err(worker_error(cfg))?;
    let mut best = None;
    for index in 0..base.candidates {
        let seed = base.seed.wrapping_add(u32::from(index));
        let mut plan = Plan::plain(text, None, Some(base.language));
        plan.instruction = base.description.clone();
        let clip = worker
            .render(plan, seed, |_| Ok(()))
            .await
            .map_err(worker_error(cfg))?;
        let score = if let Some(model) = &mut classifier {
            let Some(score) = verify::design_score(model, &clip, text, base.language)? else {
                continue;
            };
            score
        } else {
            0.
        };
        if best
            .as_ref()
            .is_none_or(|(previous, _, _)| score > *previous)
        {
            best = Some((score, seed, clip));
        }
    }
    worker.stop().await?;
    let (_, seed, clip) =
        best.context("no clear neutral candidate, try a different seed or description")?;
    let origin = match base.description {
        Some(description) => Origin::Design {
            designer: "qwen-voicedesign".into(),
            description,
            seed,
        },
        None => Origin::Generated {
            generator: "higgs".into(),
            seed,
        },
    };
    save(dir, &clip, text, base.language, "neutral", origin)
}

pub(crate) async fn bootstrap(cfg: &Config, runtime: &Runtime) -> Result<()> {
    let root = cfg.voice_dir.parent().context("missing voice parent")?;
    private_dir(root)?;
    let staging = tempfile::tempdir_in(root)?;
    render_base(
        staging.path(),
        cfg,
        runtime,
        Base {
            language: "en",
            description: None,
            seed: 42,
            candidates: 1,
            tools_dir: None,
        },
    )
    .await?;
    setup::install_import(staging.path(), &cfg.voice_dir)?;
    eprintln!("Created test voice in {}", cfg.voice_dir.display());
    Ok(())
}

pub async fn create(opts: Create) -> Result<()> {
    let root = xdg("XDG_DATA_HOME", ".local/share")?.join("voices");
    let dest = root.join(&opts.name);
    ensure!(
        setup::absent(&dest)?,
        "refusing to overwrite voice {}",
        opts.name
    );
    let mut completion = opts.completion;
    let runtime_opts = &opts.runtime;
    let (family, model) = match opts.designer {
        Designer::Higgs => {
            ensure!(
                opts.description.is_none(),
                "Higgs uses --seed and does not accept --description"
            );
            ensure!(
                opts.model.is_none() || completion.generation.higgs_model.is_none(),
                "choose either --model or --higgs-model for the Higgs designer"
            );
            // The GGUF selects the designer here. Only request expressions explicitly.
            let model = opts.model.or(completion.generation.higgs_model.take());
            completion.fill_missing |= completion.emotions == Some(Coverage::All);
            (Family::Higgs, model)
        }
        Designer::Qwen => {
            let description = opts
                .description
                .as_deref()
                .context("Qwen VoiceDesign requires --description")?;
            validate_text(description)?;
            ensure!(description.len() <= 4096, "description exceeds 4096 bytes");
            let model = match opts.model {
                Some(path) => path,
                None => setup::package_path("qwen-voicedesign")?,
            };
            ensure!(
                model.is_file(),
                "run kirika models download qwen-voicedesign or supply --model PATH to a local Qwen3-TTS VoiceDesign GGUF"
            );
            completion.fill_missing |= completion.emotions != Some(Coverage::Available);
            (Family::Qwen, Some(model))
        }
    };
    let cfg = configuration(
        family,
        model.as_deref(),
        &runtime_opts.inference,
        runtime_opts.engine.as_deref(),
    )?;
    if family == Family::Qwen {
        crate::model_qwen::check_instructions(&cfg.model, "voice_design")?;
    } else if completion.generation_requested() {
        completion.generation.higgs_model = Some(cfg.model.clone());
    }
    let runtime = Runtime::resolve(&cfg).await.map_err(worker_error(&cfg))?;
    private_dir(&root)?;
    let staging = tempfile::tempdir_in(&root)?;
    let dir = staging.path();
    render_base(
        dir,
        &cfg,
        &runtime,
        Base {
            language: &opts.language,
            description: opts.description,
            seed: runtime_opts.seed,
            candidates: opts.candidates,
            tools_dir: runtime_opts.tools_dir.as_deref(),
        },
    )
    .await?;
    let variants = completion.finish(dir, &opts.language, runtime_opts).await?;
    setup::install_import(dir, &dest)?;
    println!("{}", json!({"voice":opts.name,"variants":variants}));
    Ok(())
}

pub async fn enrich(opts: Enrich) -> Result<()> {
    let dir = voices::installed(&opts.name)?;
    Reference::load(&dir)?;
    let before = missing(&dir)?;
    let labels: Vec<_> = before
        .into_iter()
        .filter(|label| opts.emotions.iter().any(|s| s == "all" || s == *label))
        .collect();
    if !labels.is_empty() {
        let metadata = Manifest::read(&dir)?;
        let language = opts
            .language
            .as_deref()
            .or_else(|| metadata.as_ref().map(|m| m.language.as_str()))
            .unwrap_or("en");
        let staging = tempfile::tempdir_in(&dir)?;
        opts.generation
            .generate(&dir, staging.path(), &labels, language, &opts.runtime)
            .await?;
        // All worker calls and validation finish before making any pair visible.
        let dest = dir.join("emotions");
        if setup::absent(&dest)? {
            setup::install_import(staging.path(), &dest)?;
        } else {
            for label in &labels {
                setup::install_import(&staging.path().join(label), &dest.join(label))?;
            }
        }
    }
    println!(
        "{}",
        json!({"voice":opts.name,"generated":labels,"missing_emotions":missing(&dir)?})
    );
    Ok(())
}

impl Generation {
    async fn generate(
        &self,
        dir: &Path,
        output: &Path,
        labels: &[&str],
        language: &str,
        opts: &RuntimeOptions,
    ) -> Result<()> {
        let cfg = configuration(
            Family::Higgs,
            self.higgs_model.as_deref(),
            &opts.inference,
            opts.engine.as_deref(),
        )?;
        let tools = opts.tools_dir.as_deref();
        let mut verifier = self
            .verify_base
            .as_ref()
            .map(|base| verify::Verifier::new(dir, base, tools, 0.65))
            .transpose()?;
        let attempts = self.attempts.unwrap_or(3);
        script("neutral", language)?;
        let library = Library::single(dir, Family::Higgs)?;
        let runtime = Runtime::resolve(&cfg).await.map_err(worker_error(&cfg))?;
        let worker = Worker::start(&cfg, &runtime, Some(&library))
            .await
            .map_err(worker_error(&cfg))?;
        for &label in labels {
            let (tag, text) = script(label, language)?;
            eprintln!("Generating {label} reference");
            let prompt = format!("<|emotion:{tag}|>{text}");
            private_dir(output)?;
            for attempt in 0..attempts {
                let seed = opts.seed.wrapping_add(u32::from(attempt));
                let can_retry = attempt + 1 < attempts;
                let clip = match worker
                    .synthesize(&prompt, None, None, seed, |_| Ok(()))
                    .await
                {
                    Ok(clip) => clip,
                    Err(error) if crate::engine::diagnostic(&error) == "generation_limit" => {
                        let message = format!(
                            "Higgs reached the generation limit for the {label} reference at seed {seed}"
                        );
                        if !can_retry {
                            return Err(error).context(format!(
                                "{message} on attempt {attempts}. Try a different seed"
                            ));
                        }
                        eprintln!("{message}. Retrying with seed {}", seed.wrapping_add(1));
                        continue;
                    }
                    Err(error) => return Err(worker_error(&cfg)(error)),
                };
                if clip.seconds() < 1. && can_retry {
                    eprintln!("Retrying short {label} reference");
                    continue;
                }
                let candidate = tempfile::tempdir_in(output)?;
                save(
                    candidate.path(),
                    &clip,
                    text,
                    language,
                    label,
                    Origin::Generated {
                        generator: "higgs".into(),
                        seed,
                    },
                )?;
                if let Some(verifier) = &mut verifier {
                    let result =
                        verifier.score(&candidate.path().join("reference.wav"), text, label)?;
                    eprintln!("{label} seed {seed}: {}", serde_json::to_string(&result)?);
                    if !result.passed {
                        ensure!(
                            can_retry,
                            "no acceptable {label} reference after {attempts} attempts"
                        );
                        continue;
                    }
                }
                fs::rename(candidate.path(), output.join(label))?;
                break;
            }
        }
        worker.stop().await
    }
}

// Deliberately use different, semantically appropriate scripts. Keep control
// tags out of transcripts, including when reusing the clip with another model.
pub(crate) fn script(label: &str, language: &str) -> Result<(&'static str, &'static str)> {
    let (tag, en, ja, zh, ko) = match label {
        "neutral" => (
            "",
            crate::SCRIPT,
            "おはようございます。今日の予定を確認しました。午後の会議は三時から始まります。",
            "早上好，今天的日程已经确认了，下午的会议三点开始。",
            "안녕하세요. 오늘 일정을 확인했습니다. 오후 회의는 세 시에 시작합니다.",
        ),
        "happy" => (
            "elation",
            "We did it! After all that work, everything is finally ready. I am so happy!",
            "やった！あんなに頑張った甲斐があったね。本当に嬉しい！",
            "太好了！我们终于成功了，我真的太开心了！",
            "해냈어요! 드디어 성공했어요. 정말 기뻐요!",
        ),
        "angry" => (
            "anger",
            "Stop it right now! I asked you three times to leave that alone!",
            "もうやめて！それに触らないでって、何度も言ったでしょう！",
            "马上住手！我说了多少次，别碰那个东西！",
            "당장 그만하세요! 그걸 만지지 말라고 몇 번이나 말했잖아요!",
        ),
        "sad" => (
            "sadness",
            "I thought we would have more time together. I am going to miss you so much.",
            "もっと一緒にいられると思っていたのに。とても寂しいよ。",
            "我以为我们还能在一起久一点。我会很想你的。",
            "조금 더 함께할 수 있을 줄 알았어요. 정말 보고 싶을 거예요.",
        ),
        "surprised" => (
            "surprise",
            "Wait, is that really you? I had no idea you were coming today!",
            "えっ、本当にあなたなの？今日来るなんて聞いてなかったよ！",
            "什么，真的是你吗？我完全没想到你今天会来！",
            "어머, 정말 당신이에요? 오늘 올 줄은 전혀 몰랐어요!",
        ),
        "fearful" => (
            "fear",
            "Did you hear that noise? There is someone outside the door. Please stay here with me.",
            "今の音、聞こえた？ドアの外に誰かいるよ。お願い、そばにいて。",
            "你听到那个声音了吗？门外有人。求你别走。",
            "방금 그 소리 들었어요? 문밖에 누가 있어요. 제발 곁에 있어 줘요.",
        ),
        "disgusted" => (
            "disgust",
            "What is that awful smell? Get that rotten food away from me, please!",
            "何、このひどいにおい！腐った食べ物を早く片付けて！",
            "什么味道这么难闻？快把那些腐烂的食物拿走！",
            "이게 무슨 끔찍한 냄새예요? 저 상한 음식 좀 치워 주세요!",
        ),
        _ => bail!("unknown reference emotion"),
    };
    Ok((
        tag,
        match language {
            "en" => en,
            "ja" => ja,
            "zh" => zh,
            "ko" => ko,
            _ => bail!("no generation scripts for {language}, specify --language en, ja, zh or ko"),
        },
    ))
}
