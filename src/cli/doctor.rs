#[cfg(feature = "server")]
use super::Inference;
use super::{Output, Route};
use clap::{Args, Subcommand};

#[derive(Args)]
#[command(args_conflicts_with_subcommands = true)]
pub(crate) struct Doctor {
    #[command(subcommand)]
    pub mode: Option<DoctorMode>,
    #[command(flatten)]
    pub remote: Remote,
    #[cfg(feature = "server")]
    #[command(flatten)]
    pub local: LocalChecks,
}

#[derive(Subcommand)]
pub(crate) enum DoctorMode {
    /// Check only the HTTP destination and playback route.
    Remote(Remote),
    #[cfg(feature = "server")]
    /// Check the local setup without contacting the HTTP service.
    Local {
        #[command(flatten)]
        checks: LocalChecks,
        #[command(flatten)]
        output: Output,
    },
}

#[derive(Args)]
pub(crate) struct Remote {
    #[command(flatten)]
    pub route: Route,
    #[command(flatten)]
    pub output: Output,
}

#[cfg(feature = "server")]
#[derive(Args)]
pub(crate) struct LocalChecks {
    #[command(flatten)]
    pub inference: Inference,
    /// Skip the desktop sink check when diagnosing a headless server.
    #[arg(long)]
    pub headless: bool,
}
