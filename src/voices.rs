//! Only the desktop reads reference files. A running service keeps the same
//! set of presets through worker restarts.
mod manifest;
pub use manifest::{Manifest, Origin};
mod synthesis;
use crate::{
    Config, Family, audio, language,
    queue::Failure,
    speech::{Speech, voice_name},
    validate_text, xdg,
};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
pub(crate) use synthesis::{Adapter, Plan};

pub const EMOTIONS: &[&str] = &["happy", "angry", "sad", "surprised", "fearful", "disgusted"];

pub fn installed(name: &str) -> Result<PathBuf> {
    voice_name(name).map_err(anyhow::Error::msg)?;
    let dir = xdg("XDG_DATA_HOME", ".local/share")?
        .join("voices")
        .join(name);
    ensure!(
        dir.symlink_metadata()
            .is_ok_and(|metadata| metadata.is_dir()),
        "No installed voice named {name} at {}. Check the name or run kirika voices import",
        dir.display()
    );
    Ok(dir)
}

#[derive(Serialize)]
pub struct Reference {
    pub voice_ref: PathBuf,
    pub reference_text: String,
}

impl Reference {
    pub fn load(dir: &Path) -> Result<Self> {
        Manifest::read(dir)?;
        let voice_ref = dir.join("reference.wav");
        let transcript = dir.join("reference.txt");
        for path in [&voice_ref, &transcript] {
            let metadata = path
                .symlink_metadata()
                .with_context(|| format!("read {}", path.display()))?;
            ensure!(metadata.is_file(), "expected a regular reference file");
        }
        audio::validate_reference(&voice_ref)?;
        let script = fs::read_to_string(transcript)?;
        validate_text(&script).context("invalid reference transcript")?;
        Ok(Self {
            voice_ref: voice_ref.canonicalize()?,
            reference_text: script.trim().to_owned(),
        })
    }
}

// Built-in voice IDs from the pinned audio.cpp kokoro_tts spec. The
// phonemizer is selected by the voice, not by the pronunciation dictionary.
pub(crate) const KOKORO: &[(&str, &str, &str)] = &[
    (
        "en-us",
        "All twelve tests passed.",
        "af_alloy af_aoede af_bella af_heart af_jessica af_kore af_nicole af_nova af_river af_sarah af_sky am_adam am_echo am_eric am_fenrir am_liam am_michael am_onyx am_puck am_santa",
    ),
    (
        "en-gb",
        "All twelve tests passed.",
        "bf_alice bf_emma bf_isabella bf_lily bm_daniel bm_fable bm_george bm_lewis",
    ),
    (
        "es",
        "Todas las pruebas pasaron.",
        "ef_dora em_alex em_santa",
    ),
    ("fr-fr", "Tous les tests ont réussi.", "ff_siwis"),
    (
        "hi",
        "सभी परीक्षण सफल रहे।",
        "hf_alpha hf_beta hm_omega hm_psi",
    ),
    (
        "it",
        "Tutti i test sono stati superati.",
        "if_sara im_nicola",
    ),
    (
        "ja",
        "テストがすべて成功しました。",
        "jf_alpha jf_gongitsune jf_nezumi jf_tebukuro jm_kumo",
    ),
    (
        "pt-br",
        "Todos os testes passaram.",
        "pf_dora pm_alex pm_santa",
    ),
    (
        "zh",
        "所有测试都通过了。",
        "zf_xiaobei zf_xiaoni zf_xiaoxiao zf_xiaoyi zm_yunjian zm_yunxi zm_yunxia zm_yunyang",
    ),
];

pub fn kokoro_default() -> String {
    "af_heart".into()
}

pub fn sample(voice: &str) -> Result<(&'static str, &'static str)> {
    KOKORO
        .iter()
        .find(|(_, _, ids)| ids.split_whitespace().any(|id| id == voice))
        .map(|&(language, text, _)| (language, text))
        .with_context(|| format!("unknown Kokoro voice {voice:?}, try af_heart"))
}

pub fn kokoro_language(voice: &str) -> Result<&'static str> {
    Ok(sample(voice)?.0)
}

pub struct Library {
    language_voices: BTreeMap<String, String>,
    japanese_error: Option<Failure>,
    adapter: Adapter,
    pub default_voice: String,
    pub presets: BTreeMap<String, Reference>,
}

/// Safe for remote discovery. Keep paths and transcripts out of the API.
#[derive(Serialize)]
pub struct VoiceList {
    #[serde(skip)]
    pub adapter: Adapter,
    #[serde(skip)]
    pub variants: BTreeSet<String>,
    pub default_voice: String,
    pub voices: Vec<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub languages: BTreeMap<String, &'static str>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub language_voices: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub unavailable: BTreeMap<String, Failure>,
}

impl VoiceList {
    pub fn empty() -> Self {
        Self {
            adapter: Adapter::Higgs,
            variants: BTreeSet::new(),
            default_voice: String::new(),
            voices: vec![],
            languages: BTreeMap::new(),
            language_voices: BTreeMap::new(),
            unavailable: BTreeMap::new(),
        }
    }

    // Resolve once per request, before splitting it into synthesis chunks.
    pub fn resolve(&self, speech: &mut Speech) -> Result<(), Failure> {
        if self.adapter == Adapter::Kokoro && speech.voice.is_none() {
            let fallback = self.languages[self.default_voice.as_str()];
            let code = match speech.language.as_deref() {
                Some(tag) if tag.eq_ignore_ascii_case("en") && fallback.starts_with("en-") => {
                    fallback
                }
                Some(tag) => language::canonical(tag).ok_or(Failure::UnsupportedLanguage)?,
                None => language::detect(&speech.text, &self.language_voices, fallback)
                    .unwrap_or(fallback),
            };
            let voice = self
                .language_voices
                .get(code)
                .map(String::as_str)
                .or_else(|| language::default_voice(code))
                .ok_or(Failure::UnsupportedLanguage)?;
            speech.voice = Some(voice.to_owned());
        }
        self.validate(speech)
    }

    pub fn validate_voice(&self, voice: &str) -> Result<(), Failure> {
        if !self.voices.iter().any(|name| name == voice) {
            return Err(Failure::UnknownVoice);
        }
        if let Some(reason) = self.unavailable.get(voice) {
            return Err(*reason);
        }
        Ok(())
    }

    pub fn validate(&self, speech: &Speech) -> Result<(), Failure> {
        if let Some(voice) = &speech.voice {
            self.validate_voice(voice)?;
        }
        if matches!(self.adapter, Adapter::QwenBase | Adapter::Packaged { .. })
            && speech
                .language
                .as_deref()
                .is_some_and(|tag| language::qwen_code(tag).is_none())
        {
            return Err(Failure::UnsupportedLanguage);
        }
        let voice = speech.voice.as_deref().unwrap_or(&self.default_voice);
        self.validate_controls(voice, speech)
    }
}

pub fn japanese_error(cfg: &Config) -> Result<Option<Failure>> {
    if !cfg.model.is_file() {
        return Ok(None);
    }
    Ok(match crate::model::has_unidic(&cfg.model)? {
        Some(false) => Some(Failure::MissingUnidic),
        Some(true) if !language::has_mecab() => Some(Failure::MissingMecab),
        _ => None,
    })
}

impl Library {
    pub fn configured(cfg: &Config, discover: bool) -> Result<Self> {
        match cfg.model_family {
            Family::Qwen if let Some(speaker) = &cfg.qwen_speaker => Ok(Self {
                adapter: Adapter::Packaged {
                    instructions: cfg.speaker_instructions,
                },
                default_voice: speaker.clone(),
                japanese_error: None,
                language_voices: BTreeMap::new(),
                presets: BTreeMap::new(),
            }),
            Family::Higgs | Family::Qwen if discover => {
                let root = xdg("XDG_DATA_HOME", ".local/share")?.join("voices");
                if cfg.uses_catalog_without_reference()? {
                    return Self::references(cfg.model_family)?.discover(&root);
                }
                Self::load(&cfg.voice_dir, &root, cfg.model_family)
            }
            Family::Higgs | Family::Qwen => Self::single(&cfg.voice_dir, cfg.model_family),
            Family::Kokoro => {
                let default_code = kokoro_language(&cfg.kokoro_voice)?;
                let mut language_voices = BTreeMap::new();
                for code in &cfg.languages {
                    language_voices.insert(code.clone(), cfg.voice_for(code)?.to_owned());
                }
                language_voices.insert(default_code.into(), cfg.kokoro_voice.clone());
                let japanese_error = japanese_error(cfg)?;
                Ok(Self {
                    language_voices,
                    japanese_error,
                    adapter: Adapter::Kokoro,
                    default_voice: cfg.kokoro_voice.clone(),
                    presets: BTreeMap::new(),
                })
            }
        }
    }

    fn references(family: Family) -> Result<Self> {
        Ok(Self {
            adapter: match family {
                Family::Higgs => Adapter::Higgs,
                Family::Qwen => Adapter::QwenBase,
                Family::Kokoro => anyhow::bail!("Kokoro has no reference voices"),
            },
            language_voices: BTreeMap::new(),
            japanese_error: None,
            presets: BTreeMap::new(),
            default_voice: String::new(),
        })
    }

    pub(crate) fn single(dir: &Path, family: Family) -> Result<Self> {
        // Older configurations can point to an arbitrary directory.
        let mut library = Self::references(family)?;
        library.default_voice = dir
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| voice_name(n).ok())
            .unwrap_or_else(|| "default".into());
        let reference = Reference::load(dir).context("load default voice")?;
        library
            .presets
            .insert(library.default_voice.clone(), reference);
        Ok(library)
    }

    fn load(default: &Path, root: &Path, family: Family) -> Result<Self> {
        let mut library = Self::single(default, family)?;
        Self::add_variants(&mut library.presets, &library.default_voice, default);
        library.discover(root)
    }

    fn discover(mut self, root: &Path) -> Result<Self> {
        let entries = match fs::read_dir(root) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(self),
            Err(err) => return Err(err).context("read voices directory"),
        };
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().and_then(|n| voice_name(n).ok()) else {
                continue;
            };
            if name == self.default_voice {
                continue;
            }
            match Reference::load(&entry.path()) {
                Ok(reference) => {
                    Self::add_variants(&mut self.presets, &name, &entry.path());
                    self.presets.insert(name, reference);
                }
                Err(err) => eprintln!("Skipping invalid voice {name}: {err}"),
            }
        }
        Ok(self)
    }

    fn add_variants(presets: &mut BTreeMap<String, Reference>, name: &str, dir: &Path) {
        let variants = dir.join("emotions");
        if !variants.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return;
        }
        for label in EMOTIONS {
            let path = variants.join(label);
            if !path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                continue;
            }
            match Reference::load(&path) {
                Ok(reference) => {
                    // ':' is never valid in public voice names.
                    presets.insert(format!("{name}:{label}"), reference);
                }
                Err(err) => eprintln!("Skipping invalid {label} reference for {name}: {err}"),
            }
        }
    }

    pub fn list(&self) -> VoiceList {
        if self.adapter == Adapter::Kokoro {
            let languages: BTreeMap<_, _> = KOKORO
                .iter()
                .flat_map(|&(lang, _, ids)| {
                    ids.split_whitespace().map(move |id| (id.to_owned(), lang))
                })
                .collect();
            return VoiceList {
                adapter: self.adapter,
                variants: BTreeSet::new(),
                default_voice: self.default_voice.clone(),
                language_voices: self.language_voices.clone(),
                unavailable: languages
                    .iter()
                    .filter(|(_, lang)| **lang == "ja")
                    .filter_map(|(id, _)| self.japanese_error.map(|reason| (id.clone(), reason)))
                    .collect(),
                voices: languages.keys().cloned().collect(),
                languages,
            };
        }
        VoiceList {
            adapter: self.adapter,
            variants: self
                .presets
                .keys()
                .filter(|k| k.contains(':'))
                .cloned()
                .collect(),
            languages: BTreeMap::new(),
            language_voices: BTreeMap::new(),
            unavailable: BTreeMap::new(),
            default_voice: self.default_voice.clone(),
            voices: if matches!(self.adapter, Adapter::Packaged { .. }) {
                vec![self.default_voice.clone()]
            } else {
                self.presets
                    .keys()
                    .filter(|key| !key.contains(':'))
                    .cloned()
                    .collect()
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::symlink;

    #[test]
    fn presets_need_no_references_and_reject_higgs_controls() -> Result<()> {
        let cfg: Config = toml::from_str(
            r#"
            model_family="kokoro"
            voice_dir="/missing"
            model="/missing.gguf"
        "#,
        )?;
        let voices = Library::configured(&cfg, true)?.list();
        assert_eq!(voices.default_voice, "af_heart");
        assert_eq!(voices.voices.len(), 54);
        assert_eq!(voices.languages["zm_yunxia"], "zh");
        for id in &voices.voices {
            let speech = serde_json::from_value(json!({"text":"test","voice":id,"volume":80}))?;
            assert!(voices.validate(&speech).is_ok());
        }
        for (key, value) in [
            ("pitch", "high"),
            ("style", "whispering"),
            ("speed", "fast"),
            ("emotion", "elation"),
            ("sfx", "laughter"),
        ] {
            let speech = serde_json::from_value(json!({"text":"test",(key):value}))?;
            assert_eq!(voices.validate(&speech), Err(Failure::UnsupportedControl));
        }
        Ok(())
    }

    #[test]
    fn language_selection_and_explicit_overrides() -> Result<()> {
        let mut cfg: Config = toml::from_str(
            r#"
            model_family="kokoro"
            model="mock.gguf"
            voice_dir="/unused"
            kokoro_voice="af_bella"
        "#,
        )?;
        cfg.configure_languages(&language::LanguageOptions {
            add_language: vec!["ja-JP".into(), "ja".into(), "zh".into()],
            language_voice: vec!["ja=jm_kumo".into()],
            ..Default::default()
        })?;
        assert_eq!(cfg.languages, ["en-us", "ja", "zh"]);
        let list = Library::configured(&cfg, false)?.list();
        let phrase = "先生帰るまでにお酒が抜けるかしら";
        for (value, expected) in [
            (json!({"text": phrase}), "jm_kumo"),
            (json!({"text": "Tests passed."}), "af_bella"),
            (json!({"text": "所有测试都通过了。"}), "zf_xiaobei"),
            (json!({"text": "先生", "language":"JA-jp"}), "jm_kumo"),
            (
                json!({"text": phrase, "voice":"jf_alpha", "language":"en"}),
                "jf_alpha",
            ),
            (json!({"text": "Un test", "language":"fr"}), "ff_siwis"),
            (json!({"text": "सभी परीक्षण सफल रहे।"}), "hf_alpha"),
        ] {
            let mut speech = serde_json::from_value(value)?;
            list.resolve(&mut speech).unwrap();
            assert_eq!(speech.voice.as_deref(), Some(expected));
        }
        let mut unsupported = serde_json::from_value(json!({"text":"Hallo", "language":"de"}))?;
        assert_eq!(
            list.resolve(&mut unsupported),
            Err(Failure::UnsupportedLanguage)
        );
        Ok(())
    }

    #[test]
    fn compact_model_reports_missing_dictionary_before_speech() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut cfg: Config = toml::from_str(
            r#"
            model_family="kokoro"
            model="unused"
            voice_dir="/unused"
        "#,
        )?;
        cfg.model = tmp.path().join("renamed.gguf");
        fs::write(&cfg.model, b"GGUF mock resource paths g2p/ja.json")?;
        let list = Library::configured(&cfg, true)?.list();
        assert_eq!(list.unavailable.len(), 5);
        assert_eq!(list.unavailable["jf_alpha"], Failure::MissingUnidic);
        for value in [
            json!({"text": "先生帰るまでにお酒が抜けるかしら"}),
            json!({"text": "先生", "language":"ja"}),
            json!({"text": "先生", "voice":"jf_alpha"}),
        ] {
            let mut speech = serde_json::from_value(value)?;
            assert_eq!(list.resolve(&mut speech), Err(Failure::MissingUnidic));
        }
        fs::write(&cfg.model, b"GGUF g2p/ja.json unidic/dicrc unidic/sys.dic")?;
        assert_eq!(crate::model::has_unidic(&cfg.model)?, Some(true));
        Ok(())
    }

    fn add(root: &Path, name: &str) -> Result<PathBuf> {
        let dir = root.join(name);
        fs::create_dir(&dir)?;
        let clip = audio::Clip {
            pcm: vec![4; 2 * audio::RATE as usize],
            ..Default::default()
        };
        clip.save(&dir.join("reference.wav"))?;
        fs::write(
            dir.join("reference.txt"),
            format!("Private {name} transcript.\n"),
        )?;
        Ok(dir)
    }

    #[test]
    fn only_complete_named_references_are_published() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let default = add(root, "test")?;
        let extra = add(root, "assistant-2")?;
        add(root, ".backup")?;
        let broken = add(root, "bad")?;
        fs::write(broken.join("reference.txt"), " ")?;
        fs::create_dir(root.join("unfinished"))?;
        symlink(&default, root.join("linked"))?;
        let indirect = root.join("indirect");
        fs::create_dir(&indirect)?;
        for name in ["reference.wav", "reference.txt"] {
            symlink(default.join(name), indirect.join(name))?;
        }
        let library = Library::load(&default, root, Family::Higgs)?;
        assert_eq!(
            json!(library.list()),
            json!({
                "voices":["assistant-2","test"], "default_voice":"test"
            })
        );
        assert_eq!(
            json!(library.presets["assistant-2"]),
            json!({
                "voice_ref":extra.join("reference.wav"),
                "reference_text":"Private assistant-2 transcript."
            })
        );
        assert!(Library::load(&broken, root, Family::Higgs).is_err());
        Ok(())
    }

    #[test]
    fn custom_default_does_not_expose_unrelated_sibling_directories() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let default = add(tmp.path(), "old profile")?;
        add(tmp.path(), "private")?;
        let library = Library::load(&default, &tmp.path().join("voices"), Family::Higgs)?;
        assert_eq!(
            json!(library.list()),
            json!({"voices":["default"],"default_voice":"default"})
        );
        Ok(())
    }

    #[test]
    fn capabilities_match_each_voices_accepted_emotions() -> Result<()> {
        use crate::speech::Emotion;
        use clap::ValueEnum;

        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let default = add(root, "reader")?;
        let other = add(root, "other")?;
        add(root, "plain")?;
        for (dir, label) in [(&default, "angry"), (&other, "happy")] {
            let variants = dir.join("emotions");
            fs::create_dir(&variants)?;
            add(&variants, label)?;
        }
        let list = Library::load(&default, root, Family::Qwen)?.list();
        for (name, expected) in [
            ("reader", json!(["anger"])),
            ("other", json!(["elation", "amusement", "enthusiasm"])),
            ("plain", json!([])),
        ] {
            let report = list.capabilities(name, &Speech::default());
            assert_eq!(report["emotion"]["supported"], expected);
            assert_eq!(report["emotion"]["method"], "reference");
            for field in ["sfx", "style", "speed", "pitch"] {
                assert_eq!(report[field], json!([]));
            }
            for emotion in Emotion::value_variants() {
                let speech = Speech {
                    text: "Build failed.".into(),
                    voice: Some(name.into()),
                    emotion: Some(*emotion),
                    ..Default::default()
                };
                let advertised = report["emotion"]["supported"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(emotion));
                assert_eq!(
                    list.validate(&speech).is_ok(),
                    advertised,
                    "{name}: {emotion:?}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn qwen_selects_only_available_variants_and_keeps_input_plain() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let dir = add(root, "reader")?;
        let variants = dir.join("emotions");
        fs::create_dir(&variants)?;
        for label in EMOTIONS {
            add(&variants, label)?;
        }
        add(root, "other")?;
        let library = Library::load(&dir, root, Family::Qwen)?;
        let catalog = library.list();
        assert_eq!(
            serde_json::to_value(&catalog)?,
            json!({"default_voice":"reader","voices":["other","reader"]})
        );
        for label in EMOTIONS {
            let (emotion, _) = crate::preparation::script(label, "ja")?;
            let mut request: Speech =
                serde_json::from_value(json!({"text":"test", "emotion":emotion}))?;
            catalog.resolve(&mut request).unwrap();
            for first in [true, false] {
                let plan = library.plan(&request, "test", first);
                assert_eq!(plan.text, "test");
                assert_eq!(plan.voice.unwrap(), format!("reader:{label}"));
                assert!(plan.instruction.is_none());
            }
            request.voice = Some("other".into());
            assert_eq!(
                catalog.resolve(&mut request),
                Err(Failure::UnsupportedControl)
            );
        }
        let mut mixed: Speech =
            serde_json::from_value(json!({"text":"test","emotion":"anger","speed":"fast"}))?;
        assert_eq!(
            catalog.resolve(&mut mixed),
            Err(Failure::UnsupportedControl)
        );
        Ok(())
    }

    #[test]
    fn emotion_presets_are_private_and_fall_back_to_the_requested_voice() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let default = add(root, "test")?;
        let extra = add(root, "other")?;
        let variants = default.join("emotions");
        fs::create_dir(&variants)?;
        for label in EMOTIONS {
            add(&variants, label)?;
        }
        let others = extra.join("emotions");
        fs::create_dir(&others)?;
        add(&others, "sad")?;
        symlink(variants.join("angry"), others.join("angry"))?;
        fs::create_dir(others.join("happy"))?;
        let legacy = add(root, "legacy")?;
        symlink(&variants, legacy.join("emotions"))?;
        let library = Library::load(&default, root, Family::Higgs)?;
        assert_eq!(library.list().voices, ["legacy", "other", "test"]);
        assert_eq!(library.presets.len(), 3 + EMOTIONS.len() + 1);
        for (emotion, label) in [
            ("elation", "happy"),
            ("amusement", "happy"),
            ("enthusiasm", "happy"),
            ("sadness", "sad"),
            ("anger", "angry"),
            ("surprise", "surprised"),
            ("fear", "fearful"),
            ("disgust", "disgusted"),
        ] {
            let request: Speech = serde_json::from_value(json!({"text":"Hi", "emotion":emotion}))?;
            assert_eq!(library.preset(&request).unwrap(), format!("test:{label}"));
            assert_eq!(
                request.prompt("Hi", true),
                format!("<|emotion:{emotion}|>Hi")
            );
        }
        for (voice, emotion, expected) in [
            ("other", "anger", "other"),
            ("other", "elation", "other"),
            ("other", "sadness", "other:sad"),
            ("legacy", "anger", "legacy"),
            ("test", "relief", "test"),
        ] {
            let request: Speech =
                serde_json::from_value(json!({"text":"Hi","voice":voice,"emotion":emotion}))?;
            assert_eq!(library.preset(&request), Some(expected));
        }
        let plain: Speech = serde_json::from_value(json!({"text":"Hi"}))?;
        assert_eq!(library.preset(&plain), None);
        assert!(
            serde_json::from_value::<Speech>(json!({"text":"Hi","voice":"test:happy"})).is_err()
        );
        Ok(())
    }
}
