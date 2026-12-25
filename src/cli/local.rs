use super::Inference;
use crate::bench;
use clap::Args;

#[derive(Args)]
pub(crate) struct Bench {
    #[command(flatten)]
    pub inference: Inference,
    #[command(flatten)]
    pub options: bench::Options,
}
