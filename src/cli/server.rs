use super::Inference;
use crate::queue::Simulation;
use clap::{Args, Subcommand};
use std::net::Ipv4Addr;

#[derive(Args)]
#[command(args_conflicts_with_subcommands = true)]
pub(crate) struct Serve {
    #[command(subcommand)]
    pub mode: Option<ServeMode>,
    #[command(flatten)]
    pub live: Live,
}

#[derive(Subcommand)]
pub(crate) enum ServeMode {
    /// Start a silent test server without a worker, model or audio device.
    Simulate {
        #[command(flatten)]
        listener: Listener,
        #[command(flatten)]
        simulation: Simulation,
    },
}

#[derive(Args)]
pub(crate) struct Listener {
    /// HTTP port to listen on. Use 0 to choose an available port.
    #[arg(long)]
    pub port: Option<u16>,
    /// IPv4 address to listen on. Use 0.0.0.0 for all IPv4 interfaces.
    #[arg(long, visible_alias = "host", default_value_t = Ipv4Addr::LOCALHOST)]
    pub bind: Ipv4Addr,
    /// Disable server audio. Client playback and file export remain available.
    #[arg(long)]
    pub headless: bool,
    /// Maximum waiting notifications, in addition to the one being processed.
    #[arg(long, default_value_t = 16, value_parser = clap::value_parser!(u16).range(1..=256))]
    pub queue_capacity: u16,
}

#[derive(Args)]
pub(crate) struct Live {
    #[command(flatten)]
    pub listener: Listener,
    #[command(flatten)]
    pub inference: Inference,
    /// Route only to a private PipeWire monitor and save its WAVs in this new directory.
    #[arg(long, conflicts_with = "headless")]
    pub isolated_dir: Option<std::path::PathBuf>,
    /// Background service managed by local MCP adapters.
    #[arg(long, hide = true)]
    pub on_demand: bool,
    /// Release worker memory after this much idle time, e.g. 15m. Reload on demand.
    #[arg(long, value_parser=crate::protocol::duration_seconds,value_name="DURATION",
          default_value_if("on_demand", "true", "15m"))]
    pub idle_unload: Option<u64>,
}
