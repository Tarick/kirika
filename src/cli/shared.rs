#[cfg(feature = "server")]
use crate::backend::Mode;
use crate::{
    client::Client,
    protocol::{self, Playback},
};
use anyhow::Result;
use clap::Args;
use std::path::PathBuf;

#[cfg(feature = "server")]
#[derive(Args, Default, PartialEq)]
pub(crate) struct Inference {
    /// Override the saved inference mode.
    #[arg(long, value_enum)]
    pub(crate) backend: Option<Mode>,
    /// Device name, description substring or PCI address. Use auto to clear a saved selector.
    #[arg(long)]
    pub(crate) device: Option<String>,
}

#[derive(Args)]
pub(crate) struct Http {
    /// HTTP destination. Overrides KIRIKA_SERVER and the saved client address.
    #[arg(long, value_name = "HOST[:PORT] or URL")]
    pub(crate) server: Option<String>,
    /// Private token file. Overrides KIRIKA_TOKEN_FILE and the saved client path.
    #[arg(long, value_name = "PATH")]
    pub(crate) token_file: Option<PathBuf>,
    #[arg(long, help = format!("Override the HTTP port (Kirika default {})", protocol::DEFAULT_PORT))]
    pub(crate) port: Option<u16>,
}

impl Http {
    pub(crate) fn control_client(&self) -> Result<Client> {
        // Status and queue requests never play audio. In particular, systemd
        // readiness probes must work independently of client playback settings.
        self.client(Some(Playback::Server))
    }

    pub(crate) fn client(&self, playback: Option<Playback>) -> Result<Client> {
        Client::new(
            self.server.as_deref(),
            self.port,
            self.token_file.as_deref(),
            playback,
        )
    }
}

#[derive(Args)]
pub(crate) struct Route {
    #[command(flatten)]
    pub(crate) http: Http,
    /// Where to play HTTP speech. Defaults to server.
    #[arg(long, value_enum)]
    pub(crate) playback: Option<Playback>,
}

impl Route {
    pub(crate) fn client(&self) -> Result<Client> {
        self.http.client(self.playback)
    }
}
