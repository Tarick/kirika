use super::Http;
#[cfg(feature = "server")]
use super::Inference;
#[cfg(feature = "server")]
use crate::{doctor, import, speech, training};
use clap::{Args, Subcommand};

#[derive(Subcommand)]
pub(crate) enum VoiceCommand {
    /// List running server voices by language, or emit compact JSON when redirected.
    List(List),
    #[cfg(feature = "server")]
    /// Import one speaker from recordings. Stop serve first.
    Import(Import),
    #[cfg(feature = "server")]
    /// Inspect a local voice and its references.
    Inspect(doctor::Inspect),
    #[cfg(feature = "server")]
    /// Play a reference through PipeWire without synthesizing speech.
    Preview(doctor::Preview),
    #[cfg(feature = "server")]
    /// Select an existing default voice. Stop serve first.
    Default(DefaultVoice),
    #[cfg(feature = "server")]
    /// Fit a speaker embedding or fine-tune Qwen3-TTS from a retained dataset.
    Train(training::Train),
    #[cfg(feature = "server")]
    /// Convert a trained voice to an audio.cpp GGUF.
    Export(training::Export),
}

#[derive(Args)]
pub(crate) struct List {
    #[command(flatten)]
    pub http: Http,
    /// Print indented JSON.
    #[arg(long)]
    pub json: bool,
}

#[cfg(feature = "server")]
#[derive(Args)]
pub(crate) struct Import {
    #[arg(value_parser = speech::voice_name)]
    pub name: String,
    #[command(flatten)]
    pub options: import::Options,
}

#[cfg(feature = "server")]
#[derive(Args)]
pub(crate) struct ImportVoice {
    #[arg(long, value_parser = speech::voice_name)]
    pub name: String,
    #[command(flatten)]
    pub options: import::Options,
}

#[cfg(feature = "server")]
#[derive(Args)]
pub(crate) struct DefaultVoice {
    #[command(flatten)]
    pub inference: Inference,
    #[arg(value_parser = speech::voice_name)]
    pub name: String,
}
