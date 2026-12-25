//! Choose delivery before rendering model-specific text. Only server-owned
//! presets and instructions may cross the worker boundary.
use super::{Library, VoiceList};
use crate::{
    queue::Failure,
    speech::{Emotion, Pitch, Sfx, Speech, Speed, Style},
};
use clap::ValueEnum;
use serde::Serialize;
use serde_json::{Value, json};
use std::borrow::Cow;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Adapter {
    Higgs,
    QwenBase,
    Packaged { instructions: bool },
    Kokoro,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum EmotionMethod {
    Tag,
    Reference,
    Instruction,
}

impl Adapter {
    fn emotion_method(self) -> Option<EmotionMethod> {
        match self {
            Self::Higgs => Some(EmotionMethod::Tag),
            Self::QwenBase => Some(EmotionMethod::Reference),
            Self::Packaged { instructions: true } => Some(EmotionMethod::Instruction),
            Self::Packaged {
                instructions: false,
            }
            | Self::Kokoro => None,
        }
    }

    fn supports_effects(self) -> bool {
        self == Self::Higgs
    }
}

pub(crate) struct Plan<'a> {
    pub model: Option<(&'a str, crate::Family)>,
    pub text: Cow<'a, str>,
    pub voice: Option<&'a str>,
    pub language: Option<&'a str>,
    pub instruction: Option<String>,
}

impl<'a> Plan<'a> {
    pub fn plain(text: &'a str, voice: Option<&'a str>, language: Option<&'a str>) -> Self {
        Self {
            model: None,
            text: text.into(),
            voice,
            language,
            instruction: None,
        }
    }
}

impl Emotion {
    fn variant(self, voice: &str) -> Option<String> {
        Some(format!("{voice}:{}", self.reference()?))
    }
}

impl VoiceList {
    fn supports_emotion(&self, voice: &str, emotion: Emotion) -> bool {
        match self.adapter.emotion_method() {
            Some(EmotionMethod::Tag | EmotionMethod::Instruction) => true,
            Some(EmotionMethod::Reference) => emotion
                .variant(voice)
                .is_some_and(|key| self.variants.contains(&key)),
            None => false,
        }
    }

    fn emotions(&self, voice: &str) -> impl Iterator<Item = Emotion> {
        Emotion::value_variants()
            .iter()
            .copied()
            .filter(|&emotion| self.supports_emotion(voice, emotion))
    }

    pub fn controls(&self, voice: &str) -> &'static [&'static str] {
        if self.adapter.supports_effects() {
            &["emotion", "sfx", "style", "pitch", "speed"]
        } else if self.emotions(voice).next().is_some() {
            &["emotion"]
        } else {
            &[]
        }
    }

    pub(super) fn validate_controls(&self, voice: &str, speech: &Speech) -> Result<(), Failure> {
        let effects = speech.sfx.is_some()
            || speech.style.is_some()
            || speech.pitch.is_some()
            || speech.speed.is_some();
        if (effects && !self.adapter.supports_effects())
            || speech
                .emotion
                .is_some_and(|e| !self.supports_emotion(voice, e))
        {
            return Err(Failure::UnsupportedControl);
        }
        Ok(())
    }

    pub fn capabilities(&self, voice: &str, defaults: &Speech) -> Value {
        fn choices<T: ValueEnum>(enabled: bool) -> &'static [T] {
            if enabled { T::value_variants() } else { &[] }
        }

        let effects = self.adapter.supports_effects();
        let mut result = json!({
            "emotion": {
                "supported": self.emotions(voice).collect::<Vec<_>>(),
                "method": self.adapter.emotion_method(),
            },
            "sfx": choices::<Sfx>(effects),
            "style": choices::<Style>(effects),
            "pitch": choices::<Pitch>(effects),
            "speed": choices::<Speed>(effects),
        });
        if let Some(name) = &defaults.profile {
            result["profile"] = json!({
                "name": name,
                "compatible": self.validate_controls(voice, defaults).is_ok(),
                "emotion": defaults.emotion,
                "sfx": defaults.sfx,
                "style": defaults.style,
                "pitch": defaults.pitch,
                "speed": defaults.speed,
                "volume": defaults.volume,
            });
        }
        result
    }
}

impl Library {
    pub fn preset<'a>(&'a self, speech: &'a Speech) -> Option<&'a str> {
        if matches!(self.adapter, Adapter::Packaged { .. }) {
            return speech.voice.as_deref();
        }
        let voice = speech.voice.as_deref().unwrap_or(&self.default_voice);
        speech
            .emotion
            .and_then(|emotion| emotion.variant(voice))
            .and_then(|key| self.presets.get_key_value(&key))
            .map(|(name, _)| name.as_str())
            .or(speech.voice.as_deref())
    }

    /// Called after VoiceList::resolve, for every chunk of a request.
    pub fn plan<'a>(&'a self, speech: &'a Speech, part: &'a str, first: bool) -> Plan<'a> {
        let mut plan = Plan::plain(part, self.preset(speech), speech.language.as_deref());
        match self.adapter {
            Adapter::Higgs => plan.text = speech.prompt(part, first).into(),
            Adapter::Packaged { instructions: true } => {
                if let Some(emotion) = speech.emotion.and_then(|e| e.to_possible_value()) {
                    plan.instruction = Some(format!("Speak with {}.", emotion.get_name()));
                }
            }
            _ => {}
        }
        plan
    }
}
