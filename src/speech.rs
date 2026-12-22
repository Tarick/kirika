//! The public speech request is shared by the CLI, HTTP service and MCP adapter.
use clap::{Args, ValueEnum};
use rmcp::schemars;
use serde::{Deserialize, Serialize};

pub fn voice_name(name: &str) -> Result<String, &'static str> {
    if (1..=64).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
    {
        Ok(name.to_owned())
    } else {
        Err(
            "use 1–64 ASCII letters, digits, underscores or hyphens, starting with a letter or digit",
        )
    }
}

pub const MAX_VOLUME: u16 = 200;
const MAX_EXPIRY: u64 = 31_536_000;

pub(crate) fn language_name(name: &str) -> Result<String, &'static str> {
    let mut parts = name.split('-');
    let primary = parts.next().unwrap_or_default();
    if name.len() <= 64
        && (1..=8).contains(&primary.len())
        && primary.bytes().all(|c| c.is_ascii_alphabetic())
        && parts.all(|part| {
            (1..=8).contains(&part.len()) && part.bytes().all(|c| c.is_ascii_alphanumeric())
        })
    {
        Ok(name.to_owned())
    } else {
        Err("use a language tag such as en, en-US or zh-Hant")
    }
}

#[derive(Args, Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Speech {
    /// Short plain text in the language you want spoken. Omit secrets, raw logs and model tags.
    pub text: String,
    /// Name from list_voices. Omit to use the server default.
    #[arg(long, value_parser = voice_name)]
    #[schemars(regex(pattern = r"^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$"))]
    #[serde(
        default,
        deserialize_with = "voice",
        skip_serializing_if = "Option::is_none"
    )]
    pub voice: Option<String>,
    /// Emotional tone. Omit for the voice's usual delivery.
    #[arg(long, value_enum)]
    #[serde(
        default,
        deserialize_with = "control",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) emotion: Option<Emotion>,
    /// One vocal sound at the start. Kirika supplies the sound cue.
    #[arg(long, value_enum)]
    #[serde(
        default,
        deserialize_with = "control",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) sfx: Option<Sfx>,
    /// Speaking style.
    #[arg(long, value_enum)]
    #[serde(
        default,
        deserialize_with = "control",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) style: Option<Style>,
    /// Speed relative to the voice's normal pace.
    #[arg(long, value_enum)]
    #[serde(
        default,
        deserialize_with = "control",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) speed: Option<Speed>,
    /// Pitch relative to the voice's normal pitch.
    #[arg(long, value_enum)]
    #[serde(
        default,
        deserialize_with = "control",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) pitch: Option<Pitch>,
    /// Optional name of a server-configured delivery profile.
    #[arg(long, value_parser = voice_name)]
    #[schemars(regex(pattern = r"^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$"))]
    #[serde(
        default,
        deserialize_with = "voice",
        skip_serializing_if = "Option::is_none"
    )]
    pub profile: Option<String>,
    /// Language for Kokoro voice selection and pronunciation rules, e.g. ja. A voice overrides automatic selection.
    #[arg(long, value_parser = language_name)]
    #[schemars(
        length(min = 1, max = 64),
        regex(pattern = r"^[A-Za-z]{1,8}(-[A-Za-z0-9]{1,8})*$")
    )]
    #[serde(
        default,
        deserialize_with = "language",
        skip_serializing_if = "Option::is_none"
    )]
    pub language: Option<String>,
    /// Playback volume in percent. 100 uses the original level.
    #[arg(long, value_parser = clap::value_parser!(u16).range(0..=i64::from(MAX_VOLUME)))]
    #[schemars(range(min = 0, max = 200))]
    #[serde(
        default,
        deserialize_with = "volume",
        skip_serializing_if = "Option::is_none"
    )]
    pub volume: Option<u16>,
    /// Scheduling priority. Omit for normal priority.
    #[arg(long, value_enum)]
    #[serde(
        default,
        deserialize_with = "control",
        skip_serializing_if = "Option::is_none"
    )]
    pub priority: Option<Priority>,
    /// Time after submission at which pending playback expires, in seconds.
    #[arg(long, value_parser = crate::protocol::duration_seconds)]
    #[schemars(range(min = 1, max = 31536000))]
    #[serde(
        default,
        deserialize_with = "expiry",
        skip_serializing_if = "Option::is_none"
    )]
    pub expires_in: Option<u64>,
    /// Optional identifier shared by notifications in the same group.
    #[arg(long, value_parser = voice_name)]
    #[schemars(regex(pattern = r"^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$"))]
    #[serde(
        default,
        deserialize_with = "voice",
        skip_serializing_if = "Option::is_none"
    )]
    pub group: Option<String>,
}

pub(crate) fn voice<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(d)?
        .as_deref()
        .map(voice_name)
        .transpose()
        .map_err(serde::de::Error::custom)
}

fn language<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(d)?
        .as_deref()
        .map(language_name)
        .transpose()
        .map_err(serde::de::Error::custom)
}

pub(crate) fn volume<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u16>, D::Error> {
    let volume = Option::<u16>::deserialize(d)?;
    if volume.is_some_and(|v| v > MAX_VOLUME) {
        return Err(serde::de::Error::custom("volume must be 0–200 percent"));
    }
    Ok(volume)
}

fn expiry<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    let expires_in = Option::<u64>::deserialize(d)?;
    if expires_in.is_some_and(|v| !(1..=MAX_EXPIRY).contains(&v)) {
        return Err(serde::de::Error::custom(
            "expires_in must be 1–31536000 seconds",
        ));
    }
    Ok(expires_in)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Normal,
    Urgent,
}

// Serde's enum decoder also accepts objects such as {"elation":null}.
// Require the same string choices advertised by the CLI and MCP schema.
pub(crate) fn control<'de, D: serde::Deserializer<'de>, T: ValueEnum>(
    d: D,
) -> Result<Option<T>, D::Error> {
    Option::<String>::deserialize(d)?
        .map(|value| T::from_str(&value, false).map_err(serde::de::Error::custom))
        .transpose()
}

#[derive(Clone, Copy, Debug, ValueEnum, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Emotion {
    Elation,
    Amusement,
    Enthusiasm,
    Determination,
    Pride,
    Contentment,
    Affection,
    Relief,
    Contemplation,
    Confusion,
    Surprise,
    Awe,
    Longing,
    Arousal,
    Anger,
    Fear,
    Disgust,
    Bitterness,
    Sadness,
    Shame,
    Helplessness,
}

#[derive(Clone, Copy, Debug, ValueEnum, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Sfx {
    Cough,
    Laughter,
    Crying,
    Screaming,
    Burping,
    Humming,
    Sigh,
    Sniff,
    Sneeze,
}

#[derive(Clone, Copy, Debug, ValueEnum, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Style {
    Singing,
    Shouting,
    Whispering,
}

#[derive(Clone, Copy, Debug, ValueEnum, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
#[value(rename_all = "snake_case")]
pub(crate) enum Speed {
    VerySlow,
    Slow,
    Fast,
    VeryFast,
}

#[derive(Clone, Copy, Debug, ValueEnum, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Pitch {
    Low,
    High,
}

#[cfg(feature = "server")]
impl Speech {
    /// The reference classifier has coarser labels than the Higgs prompt.
    pub fn reference_emotion(&self) -> Option<&'static str> {
        match self.emotion? {
            Emotion::Elation | Emotion::Enthusiasm | Emotion::Amusement => Some("happy"),
            Emotion::Anger => Some("angry"),
            Emotion::Sadness => Some("sad"),
            Emotion::Surprise => Some("surprised"),
            Emotion::Fear => Some("fearful"),
            Emotion::Disgust => Some("disgusted"),
            _ => None,
        }
    }

    /// Render only after validating and splitting plain text. Each worker call
    /// needs its own delivery tags, but the sound belongs to the whole job.
    pub fn prompt(&self, part: &str, first: bool) -> String {
        fn tag(out: &mut String, prefix: &str, value: Option<impl ValueEnum>) {
            if let Some(v) = value {
                out.push_str("<|");
                out.push_str(prefix);
                out.push_str(v.to_possible_value().unwrap().get_name());
                out.push_str("|>");
            }
        }
        let mut out = String::with_capacity(part.len());
        tag(&mut out, "emotion:", self.emotion);
        tag(&mut out, "style:", self.style);
        tag(&mut out, "prosody:speed_", self.speed);
        tag(&mut out, "prosody:pitch_", self.pitch);
        if first && let Some(sfx) = self.sfx {
            tag(&mut out, "sfx:", Some(sfx));
            // Higgs expects an attached onomatopoeia immediately after the tag.
            out.push_str(match sfx {
                Sfx::Cough => "Ahem",
                Sfx::Laughter => "Haha",
                Sfx::Crying => "Boohoo",
                Sfx::Screaming => "Ahh",
                Sfx::Burping => "Burp",
                Sfx::Humming => "Hmm",
                Sfx::Sigh => "Ahh",
                Sfx::Sniff => "Sff",
                Sfx::Sneeze => "Achoo",
            });
            out.push_str(", ");
        }
        out.push_str(part);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn voice_names_are_identifiers() {
        for invalid in [
            "",
            ".",
            "..",
            "../test",
            "/root",
            "a/b",
            "a b",
            "a\\b",
            &"a".repeat(65),
        ] {
            assert!(voice_name(invalid).is_err());
        }
        assert!(voice_name("Test_2-v3").is_ok());
    }

    #[test]
    fn plain_requests_keep_the_original_wire_format() {
        let request = json!({"text":"完了しました。"});
        let speech: Speech = serde_json::from_value(request.clone()).unwrap();
        assert_eq!(json!(speech), request);
        #[cfg(feature = "server")]
        assert_eq!(speech.prompt(&speech.text, true), speech.text);
    }

    #[test]
    fn notification_overrides_roundtrip_with_their_types() {
        let request = json!({
            "text":"Done.", "profile":"success", "language":"zh-Hant",
            "volume":0, "priority":"urgent", "expires_in":60, "group":"build-7"
        });
        let speech: Speech = serde_json::from_value(request.clone()).unwrap();
        assert_eq!(speech.priority, Some(Priority::Urgent));
        assert_eq!(json!(speech), request);
        for (field, value) in [
            ("profile", json!("../disabled")),
            ("group", json!("two names")),
            ("language", json!("en_US")),
            ("volume", json!(201)),
            ("volume", json!("100")),
            ("priority", json!({"urgent":null})),
            ("expires_in", json!(0)),
            ("expires_in", json!(31_536_001)),
            ("expires_in", json!("60s")),
            ("extra", json!(true)),
        ] {
            let mut request = json!({"text":"Done."});
            request[field] = value;
            assert!(
                serde_json::from_value::<Speech>(request).is_err(),
                "{field}"
            );
        }
    }

    #[test]
    fn cli_converts_expiry_units_to_seconds() {
        use clap::Parser;

        #[derive(Parser)]
        struct Command {
            #[command(flatten)]
            speech: Speech,
        }

        for (value, seconds) in [("60", 60), ("60s", 60), ("5m", 300), ("1h", 3600)] {
            let command =
                Command::try_parse_from(["speak", "--expires-in", value, "Done."]).unwrap();
            assert_eq!(command.speech.expires_in, Some(seconds));
        }
        for value in ["0s", "2d", "1.5h", "200000h", "18446744073709551615h"] {
            assert!(Command::try_parse_from(["speak", "--expires-in", value, "Done."]).is_err());
        }
    }

    #[cfg(feature = "server")]
    #[test]
    fn delivery_repeats_but_the_sound_only_occurs_once() {
        let speech: Speech = serde_json::from_value(json!({
            "text":"Done! 完了。", "voice":"test", "emotion":"elation", "sfx":"laughter",
            "style":"singing", "speed":"very_fast", "pitch":"low"
        }))
        .unwrap();
        let delivery =
            "<|emotion:elation|><|style:singing|><|prosody:speed_very_fast|><|prosody:pitch_low|>";
        assert_eq!(
            speech.prompt("Done!", true),
            format!("{delivery}<|sfx:laughter|>Haha, Done!")
        );
        assert_eq!(speech.prompt("完了。", false), format!("{delivery}完了。"));
    }
}
