//! Private job sent on stdin to the optional Rust training executable.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Deserialize, Serialize)]
pub struct Example {
    pub audio: PathBuf,
    pub text: String,
}

#[derive(Deserialize, Serialize)]
pub struct Job {
    pub weights: PathBuf,
    pub codec: PathBuf,
    pub vocab: PathBuf,
    pub merges: PathBuf,
    pub result: PathBuf,
    pub examples: Vec<Example>,
    pub epochs: u32,
    pub learning_rate: f64,
    pub cuda: bool,
    pub speaker_slot: usize,
}

#[derive(Deserialize, Serialize)]
pub struct Report {
    pub steps: u64,
    pub first_loss: f64,
    pub last_loss: f64,
}
