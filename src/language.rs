//! Languages are a setup preference. A specific voice always remains usable
//! when its own runtime resources are present, even outside the selection.
use crate::{Config, Family, voices};
use anyhow::{Context, Result, bail, ensure};
use std::{collections::BTreeMap, env, path::PathBuf, process::Command};
use whatlang::{Detector, Lang};

pub const CHOICES: &str = "English (en-US, en-GB), Spanish (es), French (fr), Hindi (hi), Italian (it), Japanese (ja), Portuguese (pt-BR), Mandarin (zh)";
pub const HIGGS_CHOICES: &str =
    "German (de), Korean (ko), Polish (pl), Russian (ru), Ukrainian (uk)";
pub const MECAB: &str = "engines/mecab/libmecab.so.2";

// Additional setup probes for Higgs. Speaking with Higgs otherwise uses its
// native text detection and is not limited to this list.
const HIGGS_SAMPLES: &[(&str, &str)] = &[
    ("de", "Alle Tests waren erfolgreich."),
    ("ko", "모든 테스트가 통과했습니다."),
    ("pl", "Wszystkie testy zakończyły się powodzeniem."),
    ("ru", "Все тесты пройдены."),
    ("uk", "Усі тести пройдено."),
];

#[derive(clap::Args, Default, PartialEq)]
pub struct LanguageOptions {
    /// Languages to test and use for voice selection, e.g. en,ja. The first is the default.
    #[arg(long, value_delimiter = ',', conflicts_with = "add_language")]
    pub languages: Vec<String>,
    /// Keep existing preferences and add a language. Repeatable.
    #[arg(long, value_delimiter = ',')]
    pub add_language: Vec<String>,
    /// Choose a Kokoro preset per language, e.g. ja=jm_kumo. Repeatable.
    #[arg(long, value_delimiter = ',', value_name = "TAG=VOICE")]
    pub language_voice: Vec<String>,
}

pub fn canonical(tag: &str) -> Option<&'static str> {
    let lower = tag.trim().to_ascii_lowercase();
    crate::speech::language_name(&lower).ok()?;
    let base = lower.split('-').next()?;
    if lower == "en-gb" || lower.starts_with("en-gb-") {
        return Some("en-gb");
    }
    voices::KOKORO
        .iter()
        .map(|row| row.0)
        .chain(HIGGS_SAMPLES.iter().map(|row| row.0))
        .find(|code| code.split('-').next() == Some(base))
}

// audio.cpp takes a base language code, while setup also stores regional tags.
pub fn qwen_code(tag: &str) -> Option<&'static str> {
    let base = tag.split('-').next()?;
    ["zh", "en", "ja", "ko", "de", "fr", "ru", "pt", "es", "it"]
        .into_iter()
        .find(|code| code.eq_ignore_ascii_case(base))
}

pub fn presets(code: &str) -> Option<&'static str> {
    voices::KOKORO
        .iter()
        .find(|row| row.0 == code)
        .map(|row| row.2)
}

pub fn sample(code: &str) -> Result<&'static str> {
    voices::KOKORO
        .iter()
        .find(|row| row.0 == code)
        .map(|row| row.1)
        .or_else(|| {
            HIGGS_SAMPLES
                .iter()
                .find(|row| row.0 == code)
                .map(|row| row.1)
        })
        .with_context(|| format!("No setup sample for {code}"))
}

fn parse(tag: &str) -> Result<&'static str> {
    canonical(tag).with_context(|| format!("Unknown setup language {tag:?}. Choose from {CHOICES}. Higgs also offers {HIGGS_CHOICES}."))
}

impl Config {
    pub fn configure_languages(&mut self, options: &LanguageOptions) -> Result<()> {
        // Migrate the single voice in earlier configurations before the user
        // changes the primary language.
        let old_language = voices::kokoro_language(&self.kokoro_voice)?;
        self.kokoro_voices
            .entry(old_language.into())
            .or_insert_with(|| self.kokoro_voice.clone());
        let mut selected = Vec::new();
        let mut add = |tag: &str| -> Result<()> {
            let code = parse(tag)?.to_owned();
            if !selected.contains(&code) {
                selected.push(code);
            }
            Ok(())
        };
        if options.languages.is_empty() {
            if self.languages.is_empty() {
                add(old_language)?;
            }
            for tag in &self.languages {
                add(tag)?;
            }
        } else {
            for tag in &options.languages {
                add(tag)?;
            }
        }
        for tag in &options.add_language {
            add(tag)?;
        }
        for entry in &options.language_voice {
            let (tag, voice) = entry
                .split_once('=')
                .context("Use --language-voice ja=jm_kumo")?;
            let code = parse(tag)?;
            ensure!(
                voices::kokoro_language(voice)? == code,
                "{voice} is not a {code} voice"
            );
            self.kokoro_voices.insert(code.into(), voice.into());
            add(code)?;
        }
        self.languages = selected;
        if let Some(first) = self.languages.iter().find(|tag| presets(tag).is_some()) {
            self.kokoro_voice = self.voice_for(first)?.to_owned();
        }
        Ok(())
    }

    pub fn voice_for(&self, code: &str) -> Result<&str> {
        if let Some(voice) = self.kokoro_voices.get(code) {
            return Ok(voice);
        }
        if voices::kokoro_language(&self.kokoro_voice)? == code {
            return Ok(&self.kokoro_voice);
        }
        default_voice(code)
            .with_context(|| format!("Kokoro has no {code} voice. Choose --model-family higgs."))
    }

    pub fn needs_japanese(&self) -> bool {
        self.model_family == Family::Kokoro && self.languages.iter().any(|s| s == "ja")
    }

    pub fn check_language_resources(&self) -> Result<()> {
        self.check_languages()?;
        if self.model_family == Family::Kokoro {
            let code = voices::kokoro_language(&self.kokoro_voice)?;
            if (self.needs_japanese() || code == "ja")
                && let Some(reason) = voices::japanese_error(self)?
            {
                bail!(reason.detail());
            }
        }
        Ok(())
    }

    pub fn check_languages(&self) -> Result<()> {
        for (code, voice) in &self.kokoro_voices {
            ensure!(
                voices::kokoro_language(voice)? == code,
                "{voice} is not a {code} voice"
            );
        }
        for code in &self.languages {
            sample(code)?;
            if self.model_family == Family::Qwen {
                ensure!(
                    qwen_code(code).is_some(),
                    "Qwen3-TTS does not support {code}"
                );
            }
            if self.model_family == Family::Kokoro {
                self.voice_for(code)?;
            }
        }
        Ok(())
    }
}

pub fn default_voice(code: &str) -> Option<&'static str> {
    if code == "en-us" {
        Some("af_heart")
    } else {
        presets(code)?.split_whitespace().next()
    }
}

pub fn private_mecab() -> Option<PathBuf> {
    crate::xdg("XDG_DATA_HOME", ".local/share")
        .ok()
        .map(|root| root.join(MECAB))
        .filter(|p| p.is_file())
}

pub fn has_mecab() -> bool {
    if let Some(path) = env::var_os("AUDIOCPP_MECAB_LIBRARY") {
        let path = PathBuf::from(path);
        return path.is_absolute() && path.is_file();
    }
    private_mecab().is_some() || system_library("libmecab.so.2").is_some()
}

fn system_library(name: &str) -> Option<PathBuf> {
    if let Some(list) = env::var_os("LD_LIBRARY_PATH")
        && let Some(path) = env::split_paths(&list)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
    {
        return Some(path);
    }
    let out = Command::new("ldconfig").arg("-p").output().ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.split_whitespace().next() == Some(name))
        .filter_map(|l| {
            l.split_once("=> ")
                .map(|(_, path)| PathBuf::from(path.trim()))
        })
        .find(|path| path.is_file())
}

// A custom worker may use a static copy. The actual synthesis probe is
// authoritative when its resources cannot be discovered from the host.
pub fn advise_espeak(embedded_data: bool) {
    let library = env::var_os("AUDIOCPP_ESPEAK_LIBRARY")
        .map(PathBuf::from)
        .or_else(|| system_library("libespeak-ng.so.1"));
    let data = env::var_os("AUDIOCPP_ESPEAK_DATA")
        .map(PathBuf::from)
        .or_else(|| Some(library.as_ref()?.parent()?.join("espeak-ng-data")));
    if library.is_none_or(|p| !p.is_file()) || (!embedded_data && data.is_none_or(|p| !p.exists()))
    {
        eprintln!(
            "Warning: could not locate the eSpeak NG runtime or its data. Kokoro uses it for English diagnostics and other languages. On Ubuntu install libespeak-ng1 and espeak-ng-data."
        );
    }
}

pub fn check_mecab_download() -> Result<()> {
    if has_mecab() {
        return Ok(());
    }
    if env::var_os("AUDIOCPP_MECAB_LIBRARY").is_some() {
        bail!("AUDIOCPP_MECAB_LIBRARY must point to a readable MeCab shared library");
    }
    ensure!(
        cfg!(all(target_os = "linux", target_arch = "x86_64"))
            && Command::new("dpkg-deb")
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success()),
        "Japanese requires libmecab.so.2. Install libmecab2 or set AUDIOCPP_MECAB_LIBRARY to its absolute path."
    );
    Ok(())
}

pub fn detect<'a>(
    text: &str,
    selected: &'a BTreeMap<String, String>,
    fallback: &'a str,
) -> Option<&'a str> {
    // Kana disambiguates mixed kanji/kana even when most characters are Han.
    if text.contains(|c| matches!(c, 'ぁ'..='ゖ' | 'ァ'..='ヺ' | 'ｦ'..='ﾝ')) {
        return Some("ja");
    }
    if text.contains(|c| matches!(c, 'ऀ'..='ॿ')) {
        return Some("hi");
    }
    if text.contains(|c| matches!(c, '㐀'..='䶿' | '一'..='鿿' | '𠀀'..='𲎯')) {
        return Some(
            if fallback == "ja" || selected.contains_key("ja") && !selected.contains_key("zh") {
                "ja"
            } else {
                "zh"
            },
        );
    }
    if !text.contains(|c: char| c.is_ascii_alphabetic() || matches!(c, 'À'..='ÿ')) {
        return None;
    }
    let mut candidates = Vec::new();
    for tag in selected.keys() {
        let lang = match tag.as_str() {
            "en-us" | "en-gb" => Lang::Eng,
            "fr-fr" => Lang::Fra,
            "es" => Lang::Spa,
            "it" => Lang::Ita,
            "pt-br" => Lang::Por,
            _ => continue,
        };
        if let Some(existing) = candidates.iter_mut().find(|(l, _)| *l == lang) {
            if tag == fallback {
                *existing = (lang, tag.as_str());
            }
        } else {
            candidates.push((lang, tag.as_str()));
        }
    }
    if candidates.len() == 1 {
        return Some(candidates[0].1);
    }
    if candidates.is_empty() {
        return None;
    }
    let info = Detector::with_allowlist(candidates.iter().map(|v| v.0).collect()).detect(text)?;
    if !info.is_reliable() {
        return None;
    }
    candidates
        .into_iter()
        .find(|v| v.0 == info.lang())
        .map(|v| v.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_choices_resolve_ambiguous_scripts() {
        let mut selected = BTreeMap::from([
            ("ja".to_owned(), "jf_alpha".to_owned()),
            ("en-gb".to_owned(), "bf_alice".to_owned()),
        ]);
        assert_eq!(detect("先生", &selected, "en-gb"), Some("ja"));
        assert_eq!(detect("Tests passed.", &selected, "ja"), Some("en-gb"));
        selected.insert("zh".into(), "zf_xiaobei".into());
        assert_eq!(detect("先生", &selected, "en-gb"), Some("zh"));
        assert_eq!(detect("先生", &selected, "ja"), Some("ja"));
        assert_eq!(detect("先生です", &selected, "zh"), Some("ja"));
        selected.insert("es".into(), "ef_dora".into());
        let spanish = "Se han completado todas las pruebas y el resultado de la instalación se puede consultar en el informe.";
        assert_eq!(detect(spanish, &selected, "en-gb"), Some("es"));
        assert_eq!(detect("42", &selected, "en-gb"), None);
    }
}
