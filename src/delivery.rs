//! Optional delivery preferences, pronunciation, quiet hours and speech segmentation.
use crate::{
    speech::{self, Emotion, Pitch, Sfx, Speech, Speed, Style},
    validate_text,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs,
    io::{ErrorKind, Read},
    mem::MaybeUninit,
    path::Path,
};

const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
const MAX_PRONUNCIATION_BYTES: usize = 512;

#[derive(Default)]
pub struct Delivery {
    profiles: BTreeMap<String, Profile>,
    pronunciation: Dictionary,
    languages: BTreeMap<String, Dictionary>,
    quiet_hours: Option<QuietHours>,
    pub volume: Option<u16>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Preferences {
    profiles: BTreeMap<String, Profile>,
    pronunciation: BTreeMap<String, String>,
    languages: BTreeMap<String, Language>,
    quiet_hours: Option<QuietHours>,
    #[serde(deserialize_with = "speech::volume")]
    volume: Option<u16>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Profile {
    #[serde(deserialize_with = "speech::voice")]
    voice: Option<String>,
    #[serde(deserialize_with = "profile_emotion")]
    emotion: Option<Emotion>,
    #[serde(deserialize_with = "speech::control")]
    sfx: Option<Sfx>,
    #[serde(deserialize_with = "speech::control")]
    style: Option<Style>,
    #[serde(deserialize_with = "speech::control")]
    speed: Option<Speed>,
    #[serde(deserialize_with = "speech::control")]
    pitch: Option<Pitch>,
    #[serde(deserialize_with = "speech::volume")]
    volume: Option<u16>,
}

fn profile_emotion<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Emotion>, D::Error> {
    use clap::ValueEnum;
    Option::<String>::deserialize(d)?
        .map(|value| {
            if value == "concern" {
                Ok(Emotion::Contemplation)
            } else {
                Emotion::from_str(&value, false).map_err(serde::de::Error::custom)
            }
        })
        .transpose()
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Language {
    pronunciation: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QuietHours {
    #[serde(deserialize_with = "clock_minutes")]
    start: u16,
    #[serde(deserialize_with = "clock_minutes")]
    end: u16,
}

fn clock_minutes<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u16, D::Error> {
    let clock = String::deserialize(d)?;
    let minutes = match clock.as_bytes() {
        [
            a @ b'0'..=b'9',
            b @ b'0'..=b'9',
            b':',
            c @ b'0'..=b'9',
            d @ b'0'..=b'9',
        ] => {
            let number =
                |first: u8, second: u8| u16::from(first - b'0') * 10 + u16::from(second - b'0');
            let hours = number(*a, *b);
            let minutes = number(*c, *d);
            (hours < 24 && minutes < 60).then_some(hours * 60 + minutes)
        }
        _ => None,
    };
    minutes.ok_or_else(|| serde::de::Error::custom("use a 24-hour time in HH:MM format"))
}

impl QuietHours {
    fn contains(&self, minute: u16) -> bool {
        if self.start <= self.end {
            (self.start..self.end).contains(&minute)
        } else {
            minute >= self.start || minute < self.end
        }
    }
}

impl Delivery {
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join("notifications.toml");
        let file = match fs::File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e).with_context(|| format!("open {}", path.display())),
        };
        let mut contents = String::new();
        file.take(MAX_CONFIG_BYTES + 1)
            .read_to_string(&mut contents)
            .with_context(|| format!("read {}", path.display()))?;
        ensure!(
            contents.len() as u64 <= MAX_CONFIG_BYTES,
            "{} exceeds the 1 MiB size limit",
            path.display()
        );
        Self::parse(&contents).with_context(|| format!("load {}", path.display()))
    }

    fn parse(contents: &str) -> Result<Self> {
        let config: Preferences = toml::from_str(contents)?;
        for name in config.profiles.keys() {
            speech::voice_name(name)
                .map_err(|e| anyhow::anyhow!("invalid profile {name:?}: {e}"))?;
        }
        let mut languages = BTreeMap::new();
        for (name, language) in config.languages {
            speech::language_name(&name)
                .map_err(|e| anyhow::anyhow!("invalid language {name:?}: {e}"))?;
            let dictionary = Dictionary::compile(language.pronunciation)
                .with_context(|| format!("pronunciation for {name:?}"))?;
            ensure!(
                languages
                    .insert(name.to_ascii_lowercase(), dictionary)
                    .is_none(),
                "duplicate language {name:?}"
            );
        }
        Ok(Self {
            profiles: config.profiles,
            pronunciation: Dictionary::compile(config.pronunciation)?,
            languages,
            quiet_hours: config.quiet_hours,
            volume: config.volume,
        })
    }

    pub fn apply(&self, speech: &mut Speech) -> Result<()> {
        self.apply_profile(speech)?;
        let language = speech
            .language
            .as_ref()
            .and_then(|lang| self.languages.get(&lang.to_ascii_lowercase()));
        if let Some(text) = self.pronunciation.replace(&speech.text, language)? {
            validate_text(&text).context("invalid text after pronunciation substitution")?;
            speech.text = text;
        }
        Ok(())
    }

    pub fn apply_profile(&self, speech: &mut Speech) -> Result<()> {
        let profile = speech
            .profile
            .as_ref()
            .map(|name| {
                self.profiles
                    .get(name)
                    .with_context(|| format!("unknown delivery profile {name:?}"))
            })
            .transpose()?;

        if let Some(profile) = profile {
            if speech.voice.is_none() {
                speech.voice.clone_from(&profile.voice);
            }
            speech.emotion = speech.emotion.or(profile.emotion);
            speech.sfx = speech.sfx.or(profile.sfx);
            speech.style = speech.style.or(profile.style);
            speech.speed = speech.speed.or(profile.speed);
            speech.pitch = speech.pitch.or(profile.pitch);
            speech.volume = speech.volume.or(profile.volume);
        }
        speech.volume = Some(speech.volume.or(self.volume).unwrap_or(100));
        Ok(())
    }

    pub fn quiet(&self) -> bool {
        let Some(hours) = &self.quiet_hours else {
            return false;
        };
        let mut local = MaybeUninit::<libc::tm>::uninit();
        // localtime_r writes the destination only when it returns a non-null pointer.
        let local = unsafe {
            let now = libc::time(std::ptr::null_mut());
            if now == -1 || libc::localtime_r(&now, local.as_mut_ptr()).is_null() {
                return false;
            }
            local.assume_init()
        };
        hours.contains((local.tm_hour * 60 + local.tm_min) as u16)
    }

    pub fn profile_names(&self) -> Vec<String> {
        self.profiles.keys().cloned().collect()
    }
}

#[derive(Default)]
struct Dictionary(BTreeMap<char, Vec<Rule>>);

struct Rule {
    token: String,
    spoken: String,
}

impl Dictionary {
    fn compile(entries: BTreeMap<String, String>) -> Result<Self> {
        let mut rules: BTreeMap<char, Vec<Rule>> = BTreeMap::new();
        for (token, spoken) in entries {
            ensure!(
                token.len() <= MAX_PRONUNCIATION_BYTES
                    && token.chars().any(char::is_alphanumeric)
                    && !token.chars().any(char::is_whitespace)
                    && validate_text(&token).is_ok(),
                "invalid pronunciation token {token:?}"
            );
            ensure!(
                spoken.len() <= MAX_PRONUNCIATION_BYTES && validate_text(&spoken).is_ok(),
                "invalid replacement for pronunciation token {token:?}"
            );
            let first = token.chars().next().unwrap();
            rules.entry(first).or_default().push(Rule { token, spoken });
        }
        for entries in rules.values_mut() {
            entries.sort_unstable_by_key(|rule| std::cmp::Reverse(rule.token.len()));
        }
        Ok(Self(rules))
    }

    fn matching(&self, tail: &str, first: char) -> Option<&Rule> {
        self.0
            .get(&first)?
            .iter()
            .find(|rule| tail.starts_with(&rule.token))
    }

    fn replace(&self, text: &str, language: Option<&Self>) -> Result<Option<String>> {
        if self.0.is_empty() && language.is_none_or(|dict| dict.0.is_empty()) {
            return Ok(None);
        }
        let mut iter = text.char_indices().peekable();
        let mut last = 0;
        let mut result = None::<String>;
        // Let replacements expand short messages while bounding additional text admitted for playback.
        let max_bytes = text.len().saturating_add(16 * 1024);
        while let Some((index, c)) = iter.next() {
            if text[..index].chars().next_back().is_some_and(word_char) {
                continue;
            }
            let tail = &text[index..];
            let global = self.matching(tail, c);
            let localized = language.and_then(|dict| dict.matching(tail, c));
            let rule = match (localized, global) {
                (Some(local), Some(global)) if global.token.len() > local.token.len() => global,
                (Some(local), _) => local,
                (_, Some(global)) => global,
                _ => continue,
            };
            let suffix = &tail[rule.token.len()..];
            let final_char = rule.token.chars().next_back().unwrap();
            if suffix.chars().next().is_some_and(word_char)
                || (!word_char(c) && text[..index].ends_with(c))
                || (!word_char(final_char) && suffix.starts_with(final_char))
            {
                continue;
            }
            let output = result.get_or_insert_with(|| String::with_capacity(text.len()));
            output.push_str(&text[last..index]);
            output.push_str(&rule.spoken);
            ensure!(
                output.len() <= max_bytes,
                "pronunciation expansion exceeds the speech limit"
            );
            last = index + rule.token.len();
            while iter.peek().is_some_and(|(i, _)| *i < last) {
                iter.next();
            }
        }
        if let Some(output) = result.as_mut() {
            ensure!(
                output.len().saturating_add(text.len() - last) <= max_bytes,
                "pronunciation expansion exceeds the speech limit"
            );
            output.push_str(&text[last..]);
        }
        Ok(result)
    }
}

fn word_char(c: char) -> bool {
    c.is_alphanumeric()
        || matches!(c, '_' | '\u{0300}'..='\u{036f}' | '\u{1ab0}'..='\u{1aff}'
        | '\u{1dc0}'..='\u{1dff}' | '\u{20d0}'..='\u{20ff}' | '\u{fe20}'..='\u{fe2f}')
}

/// Keep short requests together. Prefer punctuation or whitespace when the
/// worker's input budget runs out, cutting at a UTF-8 boundary as a last resort.
pub fn segments(mut text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    text = text.trim();
    while !text.is_empty() {
        let cut = segment_end(text);
        parts.push(text[..cut].trim_end());
        text = text[cut..].trim_start();
    }
    parts
}

fn segment_end(text: &str) -> usize {
    let (mut budget, mut sentence, mut word) = (240, None, None);
    let mut token_start = 0;
    let mut pending_break = false;
    let mut chars = text.char_indices().peekable();

    while let Some((index, c)) = chars.next() {
        budget -= if c.is_ascii() { 1 } else { 3 };
        let end = index + c.len_utf8();
        if budget < 0 {
            return sentence.or(word).unwrap_or(index);
        }

        if c.is_whitespace() {
            if matches!(c, '\n' | '\r') {
                sentence = Some(index);
            } else if token_start != index && !abbreviation(&text[token_start..index]) {
                word = Some(index);
            }
            token_start = end;
            pending_break = false;
        } else {
            let next = chars.peek().map(|(_, c)| *c);
            pending_break = (pending_break && (sentence_mark(c) || closing_mark(c)))
                || ends_sentence(c, &text[token_start..end], next);
            if pending_break && !next.is_some_and(closing_mark) {
                sentence = Some(end);
            }
        }
    }
    text.len()
}

fn ends_sentence(c: char, token: &str, next: Option<char>) -> bool {
    if !sentence_mark(c) {
        return false;
    }
    let has_token_continuation = next.is_some_and(|c| !c.is_whitespace() && !closing_mark(c));
    if matches!(c, '.' | '?' | '!')
        && has_token_continuation
        && (token.contains("://") || token.contains("www."))
    {
        return false;
    }
    c != '.' || (!has_token_continuation && !abbreviation(token))
}

fn sentence_mark(c: char) -> bool {
    matches!(
        c,
        '.' | '?' | '!' | '。' | '！' | '？' | '｡' | '؟' | '۔' | '।' | '॥' | '…' | '።' | '։'
    )
}

fn closing_mark(c: char) -> bool {
    matches!(
        c,
        '"' | '\'' | ')' | ']' | '}' | '”' | '’' | '»' | '」' | '』' | '）' | '】' | '》'
    )
}

fn abbreviation(token: &str) -> bool {
    let token = token.trim_end_matches(closing_mark);
    let Some(stem) = token.strip_suffix('.') else {
        return false;
    };
    let stem = stem.trim_start_matches(|c: char| !c.is_alphabetic());
    matches!(
        stem.to_ascii_lowercase().as_str(),
        "mr" | "mrs"
            | "ms"
            | "dr"
            | "prof"
            | "st"
            | "sr"
            | "jr"
            | "vs"
            | "etc"
            | "e.g"
            | "i.e"
            | "fig"
            | "no"
            | "inc"
            | "ltd"
    ) || (!stem.is_empty()
        && stem
            .split('.')
            .all(|part| part.len() == 1 && part.as_bytes()[0].is_ascii_alphabetic()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{from_value, json};

    #[test]
    fn profiles_layer_with_explicit_overrides() {
        let delivery = Delivery::parse(
            r#"
volume = 80
[profiles.warning]
emotion = "concern"
voice = "backup"
speed = "very_slow"
pitch = "low"
sfx = "sigh"
style = "whispering"
volume = 70
[profiles.success]
emotion = "elation"
"#,
        )
        .unwrap();
        assert_eq!(delivery.profile_names(), ["success", "warning"]);
        let mut request = from_value(json!({
            "text":"Check the build.", "profile":"warning", "voice":"direct", "volume":0
        }))
        .unwrap();
        delivery.apply(&mut request).unwrap();
        assert_eq!(request.voice.as_deref(), Some("direct"));
        assert_eq!(request.volume, Some(0));
        assert_eq!(
            request.prompt(&request.text, true),
            "<|emotion:contemplation|><|style:whispering|><|prosody:speed_very_slow|><|prosody:pitch_low|><|sfx:sigh|>Ahh, Check the build."
        );

        let mut request = from_value(json!({"text":"Done."})).unwrap();
        delivery.apply(&mut request).unwrap();
        assert_eq!(request.volume, Some(80));
        request.profile = Some("missing".into());
        assert!(delivery.apply(&mut request).is_err());
    }

    #[test]
    fn pronunciation_is_whole_token_nonrecursive_and_language_aware() {
        let delivery = Delivery::parse(
            r#"
[pronunciation]
"C++" = "see plus plus"
"C" = "see"
"GPU" = "graphics processor"
"Київ" = "Ки йів"
[languages.en-US.pronunciation]
"GPU" = "gee pee you"
"see" = "sea"
"#,
        )
        .unwrap();
        let mut request = from_value(json!({
            "text":"C, C++! MyC++ C++17 C+++ GPU GPUTest: Київ, Київщина. see", "language":"en-us"
        }))
        .unwrap();
        delivery.apply(&mut request).unwrap();
        assert_eq!(
            request.text,
            "see, see plus plus! MyC++ C++17 C+++ gee pee you GPUTest: Ки йів, Київщина. sea"
        );
    }

    #[test]
    fn generated_tags_and_bad_config_are_rejected() {
        let delivery = Delivery::parse("[pronunciation]\nA = '|'").unwrap();
        let mut request = from_value(json!({"text":"<A"})).unwrap();
        assert!(delivery.apply(&mut request).is_err());
        assert_eq!(request.text, "<A");
        for config in [
            "volume = 201",
            "[profiles.done]\nvolume = -1",
            "[profiles.done]\nemotion = 'fake'",
            "[profiles.done]\nfoo = true",
            "[pronunciation]\nx = '<|emotion:anger|>'",
            "[pronunciation]\nx = ''",
            "[quiet_hours]\nstart = '24:00'\nend = '07:00'",
            "[languages.en]\nfoo = 0",
            "[languages.en]\n[languages.EN]",
        ] {
            assert!(Delivery::parse(config).is_err(), "{config:?}");
        }
    }

    #[test]
    fn quiet_periods_use_local_wall_clock_intervals() {
        let hours = |start: &str, end: &str| {
            Delivery::parse(&format!("[quiet_hours]\nstart = '{start}'\nend = '{end}'"))
                .unwrap()
                .quiet_hours
                .unwrap()
        };
        let overnight = hours("22:00", "07:00");
        assert!(overnight.contains(22 * 60));
        assert!(overnight.contains(0));
        assert!(overnight.contains(7 * 60 - 1));
        assert!(!overnight.contains(7 * 60));
        assert!(!overnight.contains(22 * 60 - 1));
        let afternoon = hours("13:30", "15:00");
        assert!(afternoon.contains(13 * 60 + 30));
        assert!(!afternoon.contains(15 * 60));
        assert!(!hours("12:00", "12:00").contains(12 * 60));
    }

    #[test]
    fn segmentation_avoids_false_sentence_boundaries() {
        let text = format!(
            "Earlier sentence. {} Dr. Smith ran v3.14 and opened https://host.test/query?id=42 at 4 p.m. before {}.",
            "x".repeat(125),
            "another long section ".repeat(10)
        );
        assert_eq!(segments(&text)[0], "Earlier sentence.");
        let south_asian = "सभी काम पूरे हो गए।";
        let east_asian = "「ビルドが完了しました。」";
        for sentence in [south_asian, east_asian, "العمل انتهى؟"] {
            let text = sentence.repeat(30);
            let split = segments(&text);
            assert!(split.len() > 1);
            assert!(split.iter().all(|part| part.ends_with(sentence)));
            assert_eq!(split.concat(), text);
        }
        assert_eq!(segments(&"語".repeat(500)).concat(), "語".repeat(500));
        assert_eq!(
            segments("All twelve tests passed."),
            ["All twelve tests passed."]
        );
    }
}
