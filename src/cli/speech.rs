#[cfg(feature = "server")]
use super::Inference;
use super::Route;
use crate::{
    client::RequestKind,
    speech::{self, Emotion, Pitch, Priority, Sfx, Speech, Speed, Style},
};
use clap::Args;
use std::path::PathBuf;

#[derive(Args)]
pub(crate) struct SpeechArgs {
    /// Short plain text in the language you want spoken. Omit secrets, raw logs and model tags.
    pub text: String,
    /// Voice name. Omit to use the configured default.
    #[arg(long, value_parser = speech::voice_name)]
    pub voice: Option<String>,
    /// Emotional tone. Omit for the voice's usual delivery.
    #[arg(long, value_enum)]
    pub emotion: Option<Emotion>,
    /// One vocal sound at the start. Kirika supplies the sound cue.
    #[arg(long, value_enum)]
    pub sfx: Option<Sfx>,
    /// Speaking style.
    #[arg(long, value_enum)]
    pub style: Option<Style>,
    /// Speed relative to the voice's normal pace.
    #[arg(long, value_enum)]
    pub speed: Option<Speed>,
    /// Pitch relative to the voice's normal pitch.
    #[arg(long, value_enum)]
    pub pitch: Option<Pitch>,
    /// Name of a configured delivery profile.
    #[arg(long, value_parser = speech::voice_name)]
    pub profile: Option<String>,
    /// Language for Qwen synthesis, Kokoro voice selection and pronunciation rules, e.g. ja.
    #[arg(long, value_parser = speech::language_name)]
    pub language: Option<String>,
    /// Playback volume in percent. 100 uses the original level.
    #[arg(long, value_parser = clap::value_parser!(u16).range(0..=i64::from(speech::MAX_VOLUME)))]
    pub volume: Option<u16>,
}

impl From<SpeechArgs> for Speech {
    fn from(args: SpeechArgs) -> Self {
        let SpeechArgs {
            text,
            voice,
            emotion,
            sfx,
            style,
            speed,
            pitch,
            profile,
            language,
            volume,
        } = args;
        Speech {
            text,
            voice,
            emotion,
            sfx,
            style,
            speed,
            pitch,
            profile,
            language,
            volume,
            priority: None,
            expires_in: None,
            group: None,
        }
    }
}

#[cfg(feature = "server")]
#[derive(Args)]
pub(crate) struct Speak {
    #[command(flatten)]
    pub inference: Inference,
    #[command(flatten)]
    pub speech: SpeechArgs,
    /// Silently save a new WAV file.
    #[arg(long)]
    pub output: Option<PathBuf>,
    #[arg(long, default_value_t = 42)]
    pub seed: u32,
}

#[derive(Args)]
pub(crate) struct Notify {
    #[command(flatten)]
    pub route: Route,
    #[command(flatten)]
    pub speech: SpeechArgs,
    /// Scheduling priority. Omit for normal priority.
    #[arg(long, value_enum)]
    pub priority: Option<Priority>,
    /// Time after submission at which pending playback expires, in seconds.
    #[arg(long, value_parser = crate::protocol::duration_seconds)]
    pub expires_in: Option<u64>,
    /// Optional identifier shared by notifications in the same group.
    #[arg(long, value_parser = speech::voice_name)]
    pub group: Option<String>,
    /// Optional Idempotency-Key for safe HTTP retries.
    #[arg(long)]
    pub event_id: Option<String>,
    /// Wait for the terminal job state and exit unsuccessfully on failure.
    #[arg(long)]
    pub wait: bool,
    /// Download a new WAV file from the server without playing it.
    #[arg(long, conflicts_with = "playback")]
    pub output: Option<PathBuf>,
}

impl Notify {
    pub async fn run(self) -> anyhow::Result<()> {
        let Self {
            route,
            speech,
            priority,
            expires_in,
            group,
            event_id,
            wait,
            output,
        } = self;
        let speech = Speech {
            priority,
            expires_in,
            group,
            ..speech.into()
        };
        route
            .client()?
            .print(RequestKind::Notify {
                speech,
                event_id,
                wait,
                output,
            })
            .await
    }
}
