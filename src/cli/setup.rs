#[cfg(feature = "server")]
use crate::setup::Choice;
use crate::{client, setup::Startup};
use clap::{Args, Subcommand};
use std::path::PathBuf;

// Bare setup uses the saved role or the wizard. Explicit modes accept only
// their own parameters. Never combine automatic overrides with another mode.
#[derive(Args)]
#[command(args_conflicts_with_subcommands = true)]
pub(crate) struct Setup {
    #[command(subcommand)]
    pub mode: Option<Mode>,
    #[command(flatten)]
    pub automatic: Options,
}

#[derive(Subcommand)]
pub(crate) enum Mode {
    /// Install the CLI and MCP adapter for an HTTP server.
    Client(Client),
    #[cfg(feature = "server")]
    /// Prepare local desktop speech.
    Local(Desktop),
    #[cfg(feature = "server")]
    /// Prepare local inference without a desktop audio session.
    Headless(Desktop),
}

#[derive(Args)]
pub(crate) struct Client {
    #[command(flatten)]
    pub common: Common,
    #[command(flatten)]
    pub settings: client::Settings,
}

#[cfg(feature = "server")]
#[derive(Args)]
pub(crate) struct Desktop {
    #[command(flatten)]
    pub common: Common,
    #[command(flatten, next_help_heading = "Manual configuration")]
    pub manual: Manual,
    #[command(flatten, next_help_heading = "Local setup")]
    pub local: Local,
}

#[cfg(feature = "server")]
#[derive(Args, Default)]
pub(crate) struct Manual {
    /// Validate and save settings using existing files, without installing or downloading anything.
    #[arg(long, conflicts_with_all = ["portable", "models_dir", "codex", "claude", "with_import", "startup", "systemd"])]
    pub configure_only: bool,
    /// Path to a CUDA-enabled audio.cpp worker.
    #[arg(long, requires = "configure_only")]
    pub cuda_engine: Option<PathBuf>,
    /// Path to a Vulkan-enabled audio.cpp worker.
    #[arg(long, requires = "configure_only")]
    pub vulkan_engine: Option<PathBuf>,
    /// Default speaker for a Qwen CustomVoice GGUF.
    #[arg(long, requires_all = ["configure_only", "model"], conflicts_with = "voice", value_parser = crate::speech::voice_name)]
    pub speaker: Option<String>,
    /// Enable emotion instructions for a compatible Qwen CustomVoice speaker.
    #[arg(long, requires = "speaker")]
    pub speaker_instructions: bool,
}

// Collect the actual fields, including nested flattened groups. A newly added
// local option must also conflict with migration and client configuration.
fn argument_ids<T: Args>() -> Vec<clap::Id> {
    T::augment_args(clap::Command::new("options"))
        .get_arguments()
        .map(|arg| arg.get_id().clone())
        .collect()
}

#[derive(Args, Default)]
#[command(group(clap::ArgGroup::new("migration")
    .args(["move_home", "move_models"])
    .conflicts_with_all(argument_ids::<Common>().into_iter().filter(|id| id != "yes"))
    .conflicts_with_all(argument_ids::<client::Settings>())))]
#[cfg_attr(feature = "server", command(group(clap::ArgGroup::new("local_setup")
    .args(argument_ids::<Local>())
    .multiple(true)
    .conflicts_with("migration")
    .conflicts_with_all(argument_ids::<client::Settings>()))))]
pub(crate) struct Options {
    #[arg(skip)]
    pub role: Role,
    #[cfg(feature = "server")]
    #[arg(skip)]
    pub manual: Manual,
    #[command(flatten)]
    pub common: Common,
    /// Relocate managed weights and update the saved model path.
    #[arg(long)]
    pub move_models: Option<PathBuf>,
    /// Relocate a managed installation to a new directory.
    #[arg(long)]
    pub move_home: Option<PathBuf>,
    #[command(flatten, next_help_heading = "Client settings")]
    pub settings: client::Settings,
    #[command(flatten, next_help_heading = "Local setup")]
    pub local: Local,
}

#[derive(Args, Default)]
pub(crate) struct Common {
    /// Disable shortcuts, shell completions and external integrations. Requires a custom home.
    #[arg(long, conflicts_with_all = ["codex", "claude"])]
    pub portable: bool,
    /// Set the model storage directory shown by kirika paths. Existing files remain user-owned.
    #[arg(long, value_name = "DIR")]
    pub models_dir: Option<PathBuf>,
    /// Register the MCP adapter and install the kirika-mcp skill for Codex.
    #[arg(long)]
    pub codex: bool,
    /// Register the MCP adapter and install the kirika-mcp skill for Claude Code at user scope.
    #[arg(long)]
    pub claude: bool,
    /// Use defaults without prompts, including consent to download model weights.
    #[arg(long, short)]
    pub yes: bool,
}

#[derive(Args, Default, PartialEq)]
pub(crate) struct Local {
    /// Choose the speech model. Auto recommends hardware during installation or detects a supplied GGUF.
    #[cfg(feature = "server")]
    #[arg(long, value_enum)]
    pub model_family: Option<Choice>,
    /// Existing reference for Qwen3 Base or Higgs, or a Kokoro preset with --configure-only.
    #[cfg(feature = "server")]
    #[arg(long, value_parser=crate::speech::voice_name)]
    pub voice: Option<String>,
    /// Use an existing GGUF file in place.
    #[cfg(feature = "server")]
    #[arg(long)]
    pub model: Option<PathBuf>,
    /// Use a local audio.cpp worker instead of downloading workers.
    #[cfg(feature = "server")]
    #[arg(long)]
    pub engine: Option<PathBuf>,
    /// Download offline voice import tools (requires FFmpeg).
    #[cfg_attr(feature = "server", arg(long))]
    #[cfg_attr(not(feature = "server"), arg(skip))]
    pub with_import: bool,
    /// Local service startup. New installations default to on-demand for MCP.
    #[cfg_attr(feature = "server", arg(long, value_enum, conflicts_with = "systemd"))]
    #[cfg_attr(not(feature = "server"), arg(skip))]
    pub startup: Option<Startup>,
    /// Enable the user service at login (same as --startup login).
    #[cfg_attr(feature = "server", arg(long, conflicts_with = "portable"))]
    #[cfg_attr(not(feature = "server"), arg(skip))]
    pub systemd: bool,
    #[cfg(feature = "server")]
    #[command(flatten, next_help_heading = "Local inference")]
    pub inference: super::Inference,
    #[cfg(feature = "server")]
    #[command(flatten, next_help_heading = "Languages")]
    pub languages: crate::language::LanguageOptions,
}

#[derive(Default, PartialEq)]
pub(crate) enum Role {
    #[default]
    Auto,
    Client,
    #[cfg(feature = "server")]
    Desktop,
    Headless,
}

impl From<Setup> for Options {
    fn from(Setup { mode, automatic }: Setup) -> Self {
        match mode {
            None => automatic,
            Some(Mode::Client(Client { common, settings })) => Self {
                role: Role::Client,
                common,
                settings,
                ..Default::default()
            },
            #[cfg(feature = "server")]
            Some(Mode::Local(Desktop {
                common,
                manual,
                local,
            })) => Self {
                role: Role::Desktop,
                common,
                manual,
                local,
                ..Default::default()
            },
            #[cfg(feature = "server")]
            Some(Mode::Headless(Desktop {
                common,
                manual,
                local,
            })) => Self {
                role: Role::Headless,
                common,
                manual,
                local,
                ..Default::default()
            },
        }
    }
}
