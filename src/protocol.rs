//! HTTP conventions shared by the service, CLI and MCP adapter.
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const DEFAULT_PORT: u16 = 8765;
pub const IDEMPOTENCY_KEY: &str = "idempotency-key";
pub const PLAYBACK_HEADER: &str = "x-kirika-playback";
pub const ACK_HEADER: &str = "x-kirika-ack";
pub const JOB_HEADER: &str = "x-kirika-job-id";
pub const PCM_TYPE: &str = "audio/pcm; rate=24000; channels=1; format=s16le";
// One clip can last up to 60 seconds. Allow extra time for player startup and drain.
pub const DRAIN_TIMEOUT: Duration = Duration::from_secs(70);
pub const PCM_ARGS: &[&str] = &[
    "--raw",
    "--rate",
    "24000",
    "--channels",
    "1",
    "--format",
    "s16",
    "--latency",
    "20ms",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Playback {
    #[default]
    Server,
    Client,
    Both,
    /// Silent WAV export, selected only via --output.
    #[value(skip)]
    #[serde(skip_deserializing)]
    File,
}

impl Playback {
    pub fn name(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::Client => "client",
            Self::Both => "both",
            Self::File => "file",
        }
    }
}

pub fn valid_event_id(key: &str) -> bool {
    (1..=128).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_graphic())
}

pub fn valid_job_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

pub fn duration_seconds(value: &str) -> Result<u64, String> {
    let (digits, unit) = match value.as_bytes().last() {
        Some(b's') => (&value[..value.len() - 1], 1),
        Some(b'm') => (&value[..value.len() - 1], 60),
        Some(b'h') => (&value[..value.len() - 1], 3600),
        _ => (value, 1),
    };
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err("invalid duration".into());
    }
    digits
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(unit))
        .filter(|s| (1..=31_536_000).contains(s))
        .ok_or_else(|| "expected a duration from 1 second to 365 days, e.g. 30s, 15m or 1h".into())
}
