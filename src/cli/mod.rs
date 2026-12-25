//! The same clap tree drives parsing, help, shell completions and the CLI inventory.
mod compat;
mod doctor;
#[cfg(feature = "server")]
mod local;
#[cfg(feature = "server")]
mod models;
#[cfg(feature = "server")]
pub(crate) use models::ModelCommand;
pub(crate) mod output;
#[cfg(feature = "server")]
pub(crate) mod server;
pub(crate) mod setup;
mod shared;
mod speech;
#[cfg(test)]
mod tests;
mod voices;

use crate::{client, mcp, protocol};
use clap::{Args, Parser, Subcommand};
pub(crate) use compat::parse_cli;
pub(crate) use doctor::{Doctor, DoctorMode};
#[cfg(feature = "server")]
pub(crate) use local::Bench;
pub(crate) use output::{Format, Output};
pub(crate) use setup::Setup;
#[cfg(feature = "server")]
pub(crate) use shared::Inference;
pub(crate) use shared::{Http, Route};
pub(crate) use speech::Notify;
#[cfg(feature = "server")]
pub(crate) use speech::Speak;
use std::path::PathBuf;
pub(crate) use voices::VoiceCommand;
#[cfg(feature = "server")]
pub(crate) use voices::{DefaultVoice, DeleteVoice, Import};

#[derive(Parser)]
#[command(version)]
#[cfg_attr(feature = "server", command(about))]
#[cfg_attr(
    not(feature = "server"),
    command(about = "Kirika notification client and MCP adapter")
)]
pub(crate) struct Cli {
    /// Use a private application directory instead of XDG (also KIRIKA_HOME).
    #[arg(long, global = true)]
    pub(crate) home: Option<PathBuf>,
    #[command(subcommand)]
    pub(crate) command: Action,
}

#[derive(Subcommand)]
pub(crate) enum Action {
    /// Install Kirika or configure local speech with existing files.
    Setup(Box<Setup>),
    /// Write a completion script for this build.
    #[command(hide = true)]
    Completions(Completions),
    /// Print the resolved installation and storage locations.
    Paths(Output),
    /// Preview or remove files owned by this installation.
    Uninstall(crate::setup::Removal),
    /// Check managed files and restore missing components.
    Repair,
    /// Install a new release from GitHub.
    Update,
    #[cfg(feature = "server")]
    /// Manage additional models and their public voice names. Stop serve before changes.
    #[command(subcommand)]
    Models(ModelCommand),
    #[cfg(feature = "server")]
    /// Serve local speech over HTTP. Use "serve simulate" for silent tests.
    Serve(server::Serve),
    /// Show or update the server address, private token path and playback destination.
    Config(Config),
    /// Expose speech, voice discovery and queue controls over MCP stdio.
    Mcp(Mcp),
    #[cfg(feature = "server")]
    /// Shut down the local HTTP service started on demand by MCP.
    Shutdown,
    /// List available voices or manage local voice recordings and training.
    #[command(subcommand)]
    Voices(VoiceCommand),
    /// Check local setup, credentials and server connectivity.
    Doctor(Doctor),
    /// List active and pending notifications without exposing message text.
    Queue(List),
    /// Cancel a queued or active notification.
    Cancel(Cancel),
    /// Stop the current notification and clear pending speech.
    Stop(Http),
    /// Silence notifications until unmuted or the specified time elapses.
    Mute(Mute),
    /// End manual mute. Scheduled quiet hours still apply.
    Unmute(Http),
    /// Load the idle model now and wait for it to become available.
    Warmup(Http),
    /// Check HTTP readiness or look up an individual notification.
    Status(Status),
    #[cfg(feature = "server")]
    /// Speak locally with a dedicated worker. For HTTP speech use notify.
    Speak(Speak),
    /// Queue a notification on the Kirika server over HTTP.
    #[cfg_attr(not(feature = "server"), command(visible_alias = "speak"))]
    Notify(Notify),
    #[cfg(feature = "server")]
    /// Measure cold and warm synthesis with the configured voice.
    Bench(Bench),
}

#[derive(Args)]
pub(crate) struct Completions {
    pub shell: clap_complete::Shell,
}

#[derive(Args)]
pub(crate) struct Config {
    #[command(flatten)]
    pub settings: client::Settings,
    /// Remove the saved client settings and keep the token file.
    #[arg(long, conflicts_with_all = ["server", "token_file", "playback"])]
    pub reset: bool,
}

#[derive(Args)]
pub(crate) struct Mcp {
    #[command(flatten)]
    pub route: Route,
    #[command(flatten)]
    pub options: mcp::Options,
}

#[derive(Args)]
pub(crate) struct Cancel {
    #[command(flatten)]
    pub http: Http,
    pub id: String,
}

#[derive(Args)]
pub(crate) struct Mute {
    #[command(flatten)]
    pub http: Http,
    #[arg(long = "for", value_parser = protocol::duration_seconds, value_name = "DURATION")]
    pub seconds: Option<u64>,
}

#[derive(Args)]
pub(crate) struct List {
    #[command(flatten)]
    pub http: Http,
    #[command(flatten)]
    pub output: Output,
}

#[derive(Args)]
pub(crate) struct Status {
    #[command(flatten)]
    pub http: Http,
    #[command(flatten)]
    pub output: Output,
    pub id: Option<String>,
}
