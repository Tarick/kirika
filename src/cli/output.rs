//! Output policy for read-only CLI commands. HTTP and MCP keep their wire formats.
use clap::Args;
use serde_json::Value;
use std::io::{self, IsTerminal};

#[derive(Args, Clone, Copy, Default)]
pub(crate) struct Output {
    /// Print indented JSON. Pipes and files get compact JSON by default.
    #[arg(long, conflicts_with = "plain")]
    json: bool,
    /// Print the human-readable terminal view even when redirected.
    #[arg(long)]
    plain: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    Plain,
    Compact,
    Pretty,
}

impl Output {
    #[cfg(feature = "server")]
    pub const PLAIN: Self = Self {
        json: false,
        plain: true,
    };

    pub fn format(self) -> Format {
        self.for_terminal(io::stdout().is_terminal())
    }

    fn for_terminal(self, terminal: bool) -> Format {
        if self.json {
            Format::Pretty
        } else if self.plain || terminal {
            Format::Plain
        } else {
            Format::Compact
        }
    }
}

impl Format {
    pub fn print(self, value: &Value) {
        match self {
            Self::Plain => print!("{}", fields(value)),
            Self::Compact => println!("{value}"),
            Self::Pretty => println!("{value:#}"),
        }
    }
}

pub fn family_name(id: &str) -> &str {
    match id {
        "higgs" => "Higgs",
        "qwen3-tts" => "Qwen3-TTS",
        "kokoro" => "Kokoro",
        other => other,
    }
}

pub fn count(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

pub fn names<'a>(voices: impl IntoIterator<Item = &'a str>, default: Option<&str>) -> String {
    let mut text = String::new();
    let mut width = 0;
    for voice in voices {
        let mut name = voice.escape_debug().to_string();
        if Some(voice) == default {
            name.push_str(" ★");
        }
        let size = name.chars().count() + 2;
        if width > 0 && width + size > 80 {
            text.push('\n');
            width = 0;
        }
        text.push_str("  ");
        text.push_str(&name);
        width += size;
    }
    text
}

pub fn table<const N: usize>(headers: [&str; N], rows: Vec<[String; N]>) -> String {
    aligned(
        std::iter::once(headers.map(str::to_owned))
            .chain(rows)
            .collect(),
    )
}

fn aligned<const N: usize>(rows: Vec<[String; N]>) -> String {
    let mut widths = [0; N];
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let mut text = String::new();
    for row in rows {
        let mut line = String::new();
        for (cell, width) in row.iter().zip(widths) {
            line.push_str(&format!("{cell:width$}  "));
        }
        text.push_str(line.trim_end());
        text.push('\n');
    }
    text
}

pub fn cell(value: &Value) -> String {
    match value {
        Value::Null => "—".into(),
        Value::Bool(true) => "yes".into(),
        Value::Bool(false) => "no".into(),
        Value::String(s) => s.escape_debug().to_string(),
        Value::Array(items) if items.is_empty() => "—".into(),
        Value::Array(items) => items.iter().map(cell).collect::<Vec<_>>().join(", "),
        Value::Object(items) => items
            .iter()
            .filter(|(_, v)| !v.is_null())
            .map(|(k, v)| format!("{} {}", k.escape_debug(), cell(v)))
            .collect::<Vec<_>>()
            .join(", "),
        Value::Number(n) => n.to_string(),
    }
}

fn fields(value: &Value) -> String {
    let Some(object) = value.as_object() else {
        return format!("{}\n", cell(value));
    };
    let mut entries: Vec<_> = object
        .iter()
        .filter(|(_, value)| !value.is_null())
        .collect();
    entries.sort_by_key(|(key, _)| match key.as_str() {
        "ready" | "id" => 0,
        "state" | "mode" => 1,
        "error" | "diagnostic" | "model" | "voice" | "audio" => 2,
        _ => 3,
    });
    let mut rows = Vec::new();
    for (key, value) in entries {
        let mut label = match key.as_str() {
            "id" => "ID".into(),
            "first_pcm_ms" => "First PCM".into(),
            "pipewire_ms" => "PipeWire".into(),
            "pipewire_xruns" => "PipeWire xruns".into(),
            _ => key.trim_end_matches("_ms").replace('_', " "),
        };
        if let Some(first) = label.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        let text = match (key.as_str(), value) {
            ("device", Value::Object(device)) => {
                for (key, value) in device.iter().filter(|(_, value)| !value.is_null()) {
                    rows.push([
                        format!("Device {}", key.replace('_', " ").escape_debug()),
                        cell(value),
                    ]);
                }
                continue;
            }
            (key, Value::Number(n)) if key.ends_with("_ms") => match n.as_f64() {
                Some(ms) if n.is_f64() => format!("{ms:.2} ms"),
                _ => format!("{n} ms"),
            },
            _ => cell(value),
        };
        rows.push([label.escape_debug().to_string(), text]);
    }
    aligned(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn explicit_format_overrides_stdout_detection() {
        let auto = Output::default();
        assert_eq!(auto.for_terminal(true), Format::Plain);
        assert_eq!(auto.for_terminal(false), Format::Compact);
        for terminal in [true, false] {
            assert_eq!(
                Output { json: true, ..auto }.for_terminal(terminal),
                Format::Pretty
            );
            assert_eq!(
                Output {
                    plain: true,
                    ..auto
                }
                .for_terminal(terminal),
                Format::Plain
            );
        }
    }

    #[test]
    fn job_status_starts_with_identity_and_state_and_formats_durations() {
        let text = fields(&json!({
            "fallback_played":false, "id":"job-1", "state":"played",
            "queue_wait_ms":0.103618, "estimated_wait_ms":42,
        }));
        let mut lines = text.lines();
        assert!(lines.next().unwrap().starts_with("ID "));
        assert!(lines.next().unwrap().starts_with("State "));
        assert!(text.contains("0.10 ms") && text.contains("42 ms"));
    }

    #[test]
    fn fields_show_lists_and_nested_availability_and_escape_controls() {
        let text = fields(&json!({
            "ready": true, "default_voice": "reader\n\u{1b}[31m",
            "destinations": {"server":false,"client":true}, "languages":["en","ja"],
            "error":null
        }));
        assert!(text.contains("client yes, server no"));
        assert!(text.contains("en, ja"));
        assert!(text.contains("Default voice"));
        assert!(!text.contains("Error"));
        assert!(!text.contains('\u{1b}'));
        assert_eq!(text.lines().count(), 4);
    }
}
