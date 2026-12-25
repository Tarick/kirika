use super::Inference;
use crate::{bench, language, model::Family, speech};
use clap::Args;
use std::path::PathBuf;

#[cfg(feature = "server")]
#[derive(Args)]
pub(crate) struct Init {
    #[command(flatten)]
    pub(crate) inference: Inference,
    #[command(flatten)]
    pub(crate) languages: language::LanguageOptions,
    // Setup checks the candidate before atomically replacing a working configuration.
    #[arg(long, hide=true, value_parser=["desktop","headless"])]
    pub(crate) check_installation: Option<String>,
    /// Shared worker path for backends without a dedicated executable.
    #[arg(long)]
    pub(crate) engine: Option<PathBuf>,
    /// Path to a CUDA-enabled audiocpp_server.
    #[arg(long)]
    pub(crate) cuda_engine: Option<PathBuf>,
    /// Path to a Vulkan-enabled audiocpp_server.
    #[arg(long)]
    pub(crate) vulkan_engine: Option<PathBuf>,
    /// Family of the supplied GGUF. Detected automatically for recent audio.cpp files.
    #[arg(long, value_enum)]
    pub(crate) model_family: Option<Family>,
    /// Path to the local audio.cpp TTS GGUF.
    #[arg(long)]
    pub(crate) model: Option<PathBuf>,
    /// Packaged speaker in a Qwen3 CustomVoice GGUF. Omit for Base cloning.
    #[arg(long, requires="model", conflicts_with="voice", value_parser = speech::voice_name)]
    pub(crate) speaker: Option<String>,
    /// Select a Kokoro preset or a reference voice. Only Higgs creates new voices.
    #[arg(long, value_parser = speech::voice_name)]
    pub(crate) voice: Option<String>,
    #[arg(long, default_value_t = 42)]
    pub(crate) seed: u32,
}

#[derive(Args)]
pub(crate) struct Bench {
    #[command(flatten)]
    pub inference: Inference,
    #[command(flatten)]
    pub options: bench::Options,
}
