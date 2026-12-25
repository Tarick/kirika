use super::Output;
use crate::speech::voice_name;
use clap::Subcommand;
use std::path::PathBuf;

#[derive(Subcommand)]
pub(crate) enum ModelCommand {
    /// List available packages, including additions from models.toml.
    Catalog(Output),
    /// Download a verified package without registering it for speech.
    Download { package: String },
    /// List local models and their voice counts.
    List(Output),
    /// Show a local model and its registered voices.
    Inspect {
        id: String,
        #[command(flatten)]
        output: Output,
    },
    /// Register an existing GGUF or download pinned weights into managed storage.
    Add {
        /// Stable worker model ID, unique within this installation.
        #[arg(value_parser=voice_name)]
        id: String,
        /// Local GGUF path.
        #[arg(
            long,
            required_unless_present = "download",
            conflicts_with = "download"
        )]
        model: Option<PathBuf>,
        /// Inference package from "kirika models catalog".
        #[arg(long, value_name = "PACKAGE")]
        download: Option<String>,
        /// Select the default speaker in a Qwen CustomVoice GGUF.
        #[arg(long,value_parser=voice_name, conflicts_with="voice")]
        speaker: Option<String>,
        /// Default reference for Base or Higgs, or a Kokoro preset.
        #[arg(long,value_parser=voice_name)]
        voice: Option<String>,
        /// Enable compatible Qwen 1.7B emotion instructions.
        #[arg(long)]
        speaker_instructions: bool,
        /// Label a single-speaker CustomVoice export as trained.
        #[arg(long)]
        trained: bool,
        /// Prefix all unaliased names, for example base-.
        #[arg(long,value_parser=voice_name)]
        prefix: Option<String>,
        /// Rename a voice in the public catalog. Repeatable.
        #[arg(long = "alias", value_name = "SPEAKER=NAME")]
        aliases: Vec<String>,
    },
    /// Forget an additional model. Files are retained.
    Remove { id: String },
}
