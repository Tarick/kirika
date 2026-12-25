//! One immutable catalog per service lifetime. Only public names and capabilities
//! are serialized. A queued job keeps its model index and native speaker.
use crate::{
    Config, Family, model_qwen,
    queue::Failure,
    speech::{Speech, voice_name},
    voices::{Adapter, Library, Plan, VoiceList},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

mod commands;
pub use commands::{list_voices, register_export, run};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registration {
    pub id: String,
    pub family: Family,
    pub path: PathBuf,
    pub speaker: Option<String>,
    pub voice: Option<String>,
    #[serde(default)]
    pub speaker_instructions: bool,
    #[serde(default)]
    pub trained: bool,
    pub prefix: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub aliases: BTreeMap<String, String>,
}

pub fn default_residency() -> std::num::NonZeroUsize {
    std::num::NonZeroUsize::MIN
}

fn valid(name: &str) -> Result<()> {
    voice_name(name).map_err(anyhow::Error::msg)?;
    Ok(())
}

impl Registration {
    fn public(&self, native: &str) -> String {
        self.aliases
            .get(native)
            .cloned()
            .unwrap_or_else(|| format!("{}{native}", self.prefix.as_deref().unwrap_or_default()))
    }

    fn config(&self, base: &Config) -> Result<Config> {
        valid(&self.id)?;
        ensure!(self.path.is_absolute(), "model path must be absolute");
        ensure!(
            self.speaker.is_none() || self.voice.is_none(),
            "choose either --speaker or --voice"
        );
        let mut cfg = base.clone();
        cfg.model = self.path.clone();
        cfg.model_family = self.family;
        cfg.qwen_speaker = self.speaker.clone();
        cfg.speaker_instructions = self.speaker_instructions;
        cfg.languages.retain(|code| match self.family {
            Family::Qwen => crate::language::qwen_code(code).is_some(),
            Family::Kokoro => crate::language::presets(code).is_some(),
            Family::Higgs => true,
        });
        if self.family == Family::Kokoro {
            // Optional Japanese presets remain listed on a compact GGUF.
            if cfg.needs_japanese() && crate::voices::japanese_error(&cfg)?.is_some() {
                cfg.languages.retain(|code| code != "ja");
            }
            cfg.kokoro_voice = crate::voices::kokoro_default();
        }
        if let Some(name) = &self.voice {
            valid(name)?;
            cfg.select_voice(name)?;
        }
        Ok(cfg)
    }
}

pub struct Entry {
    pub id: String,
    pub cfg: Config,
    pub library: Library,
    pub list: VoiceList,
}

impl Entry {
    fn load(base: &Config, reg: Option<&Registration>) -> Result<Self> {
        let mut cfg = match reg {
            Some(reg) => reg
                .config(base)
                .with_context(|| format!("model {}", reg.id))?,
            None => base.clone(),
        };
        let id = reg.map_or(cfg.model_family.spec().id, |r| r.id.as_str());
        let speakers = if cfg.model_family == Family::Qwen {
            cfg.discover_speakers()?
        } else {
            vec![]
        };
        ensure!(
            speakers.is_empty() || reg.is_none_or(|r| r.voice.is_none()),
            "CustomVoice uses --speaker"
        );
        cfg.validate()
            .with_context(|| format!("check model {id}"))?;
        ensure!(
            reg.is_none_or(|r| !r.trained) || (cfg.qwen_speaker.is_some() && speakers.len() <= 1),
            "trained exports require one Qwen speaker"
        );
        let library =
            Library::configured(&cfg, true).with_context(|| format!("load voices for {id}"))?;
        cfg.default_voice = None;
        let mut list = library.list();
        if !speakers.is_empty() {
            list.voices = speakers;
        }
        if let Some(reg) = reg {
            for name in reg.aliases.keys() {
                ensure!(
                    list.voices.contains(name),
                    "unknown alias source {name} in {id}"
                );
            }
        }
        let mut entry = Self {
            id: id.into(),
            cfg,
            library,
            list,
        };
        if entry.list.default_voice.is_empty()
            && let Some(first) = entry.list.voices.first().cloned()
        {
            entry.select_default(&first)?;
        }
        Ok(entry)
    }

    fn select_default(&mut self, name: &str) -> Result<()> {
        if name != self.list.default_voice {
            if self.cfg.qwen_speaker.is_some() {
                // This name already passed the checkpoint's speaker lookup.
                self.cfg.qwen_speaker = Some(name.to_owned());
            } else {
                self.cfg.select_voice(name)?;
            }
            self.cfg.validate()?;
            self.library.default_voice = name.into();
            self.list.default_voice = name.into();
            if let Some(code) = self.list.languages.get(name) {
                self.list
                    .language_voices
                    .insert((*code).to_owned(), name.into());
            }
        }
        Ok(())
    }

    fn detail(&self, index: usize, name: &str, trained: bool) -> Detail {
        let source = match self.list.adapter {
            Adapter::Higgs | Adapter::QwenBase => "reference",
            Adapter::Packaged { .. } if trained => "trained",
            _ => "builtin",
        };
        Detail {
            model: self.id.clone(),
            family: self.cfg.model_family,
            source,
            controls: self.list.controls(name),
            index,
            native: name.to_owned(),
        }
    }
}

#[derive(Serialize)]
struct Detail {
    model: String,
    family: Family,
    source: &'static str,
    controls: &'static [&'static str],
    #[serde(skip)]
    index: usize,
    #[serde(skip)]
    native: String,
}

pub struct Resolved {
    pub speech: Speech,
    model: usize,
}

#[derive(Serialize)]
pub struct Registry {
    #[serde(skip)]
    pub models: Vec<Entry>,
    #[serde(skip)]
    pub primary: usize,
    #[serde(flatten)]
    pub list: VoiceList,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    details: BTreeMap<String, Detail>,
}

impl Registry {
    pub fn voice_catalog(&self) -> serde_json::Value {
        // Preserve the original single-model response, including for the simulator.
        if self.models.len() > 1 {
            serde_json::json!(self)
        } else {
            serde_json::json!(self.list)
        }
    }

    pub fn voice_capabilities(&self, defaults: &Speech) -> Result<serde_json::Value, Failure> {
        let public = defaults
            .voice
            .as_deref()
            .unwrap_or(&self.list.default_voice);
        self.list.validate_voice(public)?;
        // Reference keys use native names. Keep them private even for aliased voices.
        let (model, list, native) = if self.models.is_empty() {
            ("simulated", &self.list, public)
        } else {
            let (entry, native) = self.lookup(public).map_err(|_| Failure::UnknownVoice)?;
            (entry.id.as_str(), &entry.list, native)
        };
        let mut result = list.capabilities(native, defaults);
        result["voice"] = public.into();
        result["model"] = model.into();
        Ok(result)
    }

    pub fn simulated(list: VoiceList) -> Self {
        Self {
            models: vec![],
            primary: 0,
            list,
            details: BTreeMap::new(),
        }
    }

    pub fn load(cfg: &Config) -> Result<Self> {
        let mut base = cfg.clone();
        base.models.clear();
        let mut models = Vec::new();
        let mut details = BTreeMap::new();
        let mut public = VoiceList::empty();
        for (index, reg) in std::iter::once(None)
            .chain(cfg.models.iter().map(Some))
            .enumerate()
        {
            let entry = Entry::load(&base, reg)?;
            ensure!(
                !models.iter().any(|m: &Entry| m.id == entry.id),
                "duplicate model ID {}",
                entry.id
            );
            let list = &entry.list;
            for name in &list.voices {
                let key = reg.map_or_else(|| name.clone(), |r| r.public(name));
                valid(&key)?;
                ensure!(
                    !details.contains_key(&key),
                    "voice name {key} already exists. Use --alias {name}=NAME or --prefix with {}",
                    entry.id
                );
                if let Some(code) = list.languages.get(name) {
                    public.languages.insert(key.clone(), code);
                }
                if let Some(reason) = list.unavailable.get(name) {
                    public.unavailable.insert(key.clone(), *reason);
                }
                details.insert(
                    key,
                    entry.detail(index, name, reg.is_some_and(|r| r.trained)),
                );
            }
            models.push(entry);
        }
        public.default_voice = cfg
            .default_voice
            .clone()
            .unwrap_or_else(|| models[0].list.default_voice.clone());
        let default = details
            .get(&public.default_voice)
            .with_context(|| format!("unknown default voice {}", public.default_voice))?;
        let primary = default.index;
        let entry = &mut models[primary];
        entry.select_default(&default.native)?;
        // Only the default model participates in implicit language selection.
        let reg = primary.checked_sub(1).map(|index| &cfg.models[index]);
        public.language_voices = entry
            .list
            .language_voices
            .iter()
            .map(|(k, v)| (k.clone(), reg.map_or_else(|| v.clone(), |r| r.public(v))))
            .collect();
        public.voices = details.keys().cloned().collect();
        Ok(Self {
            models,
            primary,
            list: public,
            details,
        })
    }

    pub fn default_entry(&self) -> &Entry {
        &self.models[self.primary]
    }

    pub fn lookup(&self, name: &str) -> Result<(&Entry, &str)> {
        let detail = self
            .details
            .get(name)
            .with_context(|| format!("unknown voice {name}"))?;
        Ok((&self.models[detail.index], &detail.native))
    }

    pub fn resolve(&self, mut speech: Speech) -> Result<Resolved, Failure> {
        if self.models.is_empty() {
            self.list.resolve(&mut speech)?;
            return Ok(Resolved { speech, model: 0 });
        }
        let model = if let Some(name) = &speech.voice {
            let detail = self.details.get(name).ok_or(Failure::UnknownVoice)?;
            speech.voice = Some(detail.native.clone());
            detail.index
        } else {
            self.primary
        };
        let entry = &self.models[model];
        entry.list.resolve(&mut speech)?;
        if entry.cfg.qwen_speaker.is_some() {
            // Keep legacy single-speaker workers on the configured preset.
            speech.voice = (entry.list.voices.len() > 1).then(|| {
                speech
                    .voice
                    .as_deref()
                    .unwrap_or(&entry.list.default_voice)
                    .to_ascii_lowercase()
            });
        }
        Ok(Resolved { speech, model })
    }

    pub fn plan<'a>(&'a self, request: &'a Resolved, part: &'a str, first: bool) -> Plan<'a> {
        let entry = &self.models[request.model];
        let mut plan = entry.library.plan(&request.speech, part, first);
        plan.model = Some((&entry.id, entry.cfg.model_family));
        plan
    }
}

impl Config {
    /// Preserve the spelling of existing --speaker defaults in public names.
    pub fn discover_speakers(&mut self) -> Result<Vec<String>> {
        let Some(mut names) = model_qwen::speakers(&self.model)? else {
            return Ok(vec![]);
        };
        if let Some(speaker) = &self.qwen_speaker {
            let name = names
                .iter_mut()
                .find(|n| n.eq_ignore_ascii_case(speaker))
                .with_context(|| format!("Qwen model has no speaker {speaker}"))?;
            name.clone_from(speaker);
        } else if let Some(first) = names.first() {
            self.qwen_speaker = Some(first.clone());
        }
        Ok(names)
    }
}
