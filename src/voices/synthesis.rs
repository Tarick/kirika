//! Choose delivery before rendering model-specific text. Only server-owned
//! presets and instructions may cross the worker boundary.
use super::{Library, VoiceList};
use crate::{queue::Failure, speech::Speech};
use clap::ValueEnum;
use std::borrow::Cow;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Adapter {
    Higgs,
    QwenBase,
    Packaged { instructions: bool },
    Kokoro,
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

impl VoiceList {
    pub(super) fn validate_controls(&self, speech: &Speech) -> Result<(), Failure> {
        if self.adapter == Adapter::Higgs {
            return Ok(());
        }
        if speech.sfx.is_some()
            || speech.style.is_some()
            || speech.pitch.is_some()
            || speech.speed.is_some()
        {
            return Err(Failure::UnsupportedControl);
        }
        if speech.emotion.is_none() {
            return Ok(());
        }
        match self.adapter {
            Adapter::Packaged { instructions: true } => Ok(()),
            Adapter::QwenBase
                if speech
                    .variant(&self.default_voice)
                    .is_some_and(|key| self.variants.contains(&key)) =>
            {
                Ok(())
            }
            _ => Err(Failure::UnsupportedControl),
        }
    }
}

impl Speech {
    fn variant(&self, default: &str) -> Option<String> {
        let label = self.reference_emotion()?;
        Some(format!(
            "{}:{label}",
            self.voice.as_deref().unwrap_or(default)
        ))
    }
}

impl Library {
    pub fn preset<'a>(&'a self, speech: &'a Speech) -> Option<&'a str> {
        if matches!(self.adapter, Adapter::Packaged { .. }) {
            return speech.voice.as_deref();
        }
        speech
            .variant(&self.default_voice)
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
