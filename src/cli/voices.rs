#[cfg(feature = "server")]
use super::Inference;
use super::List;
#[cfg(feature = "server")]
use crate::{doctor, import, speech, training};
use clap::{Args, Subcommand};

#[derive(Subcommand)]
pub(crate) enum VoiceCommand {
    /// List voices by model, source and language.
    #[cfg_attr(
        feature = "server",
        command(
            after_help = "Reads local configuration unless a server, port or token file is specified or configured."
        )
    )]
    List(VoiceList),
    #[cfg(feature = "server")]
    /// Import one speaker from recordings. Stop serve first.
    Import(Import),
    #[cfg(feature = "server")]
    /// Generate a seeded Higgs voice or design one from a description with Qwen.
    Create(crate::preparation::Create),
    #[cfg(feature = "server")]
    /// Permanently remove a local voice or its training results. Stop serve first.
    Delete(DeleteVoice),
    #[cfg(feature = "server")]
    /// Generate missing expressions from an installed reference using Higgs.
    Enrich(crate::preparation::Enrich),
    #[cfg(feature = "server")]
    /// Measure speaker, transcript and emotion agreement on references or speech.
    Verify(crate::preparation::verify::Verify),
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
pub(crate) struct VoiceList {
    #[command(flatten)]
    list: List,
    #[cfg(feature = "server")]
    /// Read local configuration, ignoring saved and environment connection settings.
    #[arg(long, conflicts_with_all = ["remote", "server", "port", "token_file"])]
    local: bool,
    #[cfg(feature = "server")]
    /// Query the running service, including the default loopback server.
    #[arg(long)]
    remote: bool,
}

impl VoiceList {
    pub(crate) async fn run(self) -> anyhow::Result<()> {
        let List { http, output } = self.list;
        let format = output.format();
        #[cfg(feature = "server")]
        if self.local {
            return crate::registry::list_voices(format);
        }
        let client = http.control_client()?;
        #[cfg(feature = "server")]
        if !self.remote && http.port.is_none() && client.local_profile {
            return crate::registry::list_voices(format);
        }
        client
            .display(crate::client::RequestKind::Voices, format)
            .await
    }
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
pub(crate) struct DefaultVoice {
    #[command(flatten)]
    pub inference: Inference,
    #[arg(value_parser = speech::voice_name)]
    pub name: String,
}

#[cfg(feature = "server")]
#[derive(Args)]
pub(crate) struct DeleteVoice {
    /// Installed voice name. By default this deletes references, emotions, dataset and training results.
    #[arg(value_parser = speech::voice_name)]
    pub name: String,
    /// Delete only checkpoints and exports, keeping references and the dataset.
    #[arg(long)]
    pub trained_only: bool,
    /// With --trained-only, limit deletion to one training method.
    #[arg(long, value_enum, requires = "trained_only")]
    pub method: Option<training::Method>,
    /// Show what would be deleted without changing anything.
    #[arg(long)]
    pub dry_run: bool,
    /// Skip the confirmation prompt.
    #[arg(short, long)]
    pub yes: bool,
}
