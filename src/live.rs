//! Resident speech worker, streaming playback and offline error announcements.
use crate::{
    Config, Worker,
    audio::{self, Clip},
    backend::Runtime,
    cache::Cache,
    playback::{self, Player},
    private_dir,
    protocol::Playback,
    queue::{Failure, Phase, Progress, Readiness},
    registry::{Registry, Resolved},
};
use anyhow::{Context, Result};
use serde_json::json;
use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::PathBuf,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

pub struct Live {
    pub voices: std::sync::Arc<Registry>,
    runtime: Runtime,
    worker: Option<Worker>,
    cache: Option<Cache>,
    audio_ready: Option<bool>,
    idle: bool,
    headless: bool,
    isolated: Option<PathBuf>,
    log_dir: PathBuf,
}

impl Live {
    pub async fn new(cfg: Config, isolated: Option<PathBuf>, headless: bool) -> Result<Self> {
        let voices = std::sync::Arc::new(Registry::load(&cfg)?);
        let runtime = Runtime::resolve(&cfg).await?;
        let log_dir = crate::paths::logs()?;
        private_dir(&log_dir)?;
        if let Some(dir) = &isolated {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(dir)
                .context("provide a new directory for isolated PipeWire recordings")?;
        }
        Ok(Self {
            voices,
            runtime,
            worker: None,
            cache: None,
            audio_ready: None,
            idle: false,
            headless,
            isolated,
            log_dir,
        })
    }

    pub fn status(&self) -> Readiness {
        let model = if self.worker.is_some() {
            "ready"
        } else if self.idle {
            "idle"
        } else if self.cache.is_none() {
            "warming"
        } else {
            "unavailable"
        };
        let mut runtime = json!(self.runtime);
        runtime["model_family"] = json!(self.voices.default_entry().cfg.model_family);
        runtime["default_voice"] = json!(self.voices.list.default_voice);
        runtime["requested_backend"] = json!(self.voices.default_entry().cfg.backend);
        runtime["default_model"] = json!(self.voices.default_entry().id);
        runtime["registered_models"] = json!(self.voices.models.len());
        runtime["max_loaded_models"] = json!(self.voices.default_entry().cfg.max_loaded_models);
        runtime["output"] = json!(if self.headless {
            "headless"
        } else if self.isolated.is_some() {
            "isolated"
        } else {
            "default"
        });
        Readiness {
            mode: "live",
            model,
            voice: if self.idle { "ready" } else { model },
            fallback_cache: if self.cache.is_some() {
                "ready"
            } else {
                "warming"
            },
            audio: if self.headless {
                "disabled"
            } else if self.audio_ready == Some(true) {
                "ready"
            } else {
                "unavailable"
            },
            runtime,
        }
    }

    async fn load(&mut self) -> Result<()> {
        let worker = Worker::registered(&self.voices, &self.runtime).await?;
        worker.warmup().await?;
        let cache = Cache::prepare(&self.voices.default_entry().cfg, &worker).await?;
        self.idle = false;
        self.worker = Some(worker);
        self.cache = Some(cache);
        Ok(())
    }

    pub async fn start(&mut self) -> Result<()> {
        self.load().await?;
        self.check_output().await;
        Ok(())
    }

    async fn check_output(&mut self) {
        if self.headless {
            return;
        }
        let Some(cache) = &self.cache else { return };
        let ready = playback::check(self.isolated.is_some(), cache.sample())
            .await
            .is_ok();
        self.set_audio_ready(ready);
    }

    fn set_audio_ready(&mut self, ready: bool) {
        if self.audio_ready.replace(ready) == Some(ready) {
            return;
        }
        if ready {
            eprintln!("PipeWire playback ready");
        } else {
            eprintln!("PipeWire output unavailable, waiting for recovery");
        }
    }

    pub fn loaded(&self) -> bool {
        self.worker.is_some()
    }

    pub async fn unload(&mut self) {
        self.shutdown().await;
        self.idle = true;
        eprintln!("Released idle speech worker");
    }

    pub async fn shutdown(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.stop().await;
        }
    }

    pub async fn check(&mut self) {
        if self.worker.as_mut().is_some_and(|worker| !worker.alive()) {
            self.shutdown().await;
        }
        if self.audio_ready == Some(true)
            && self.isolated.is_none()
            && !playback::sink_present().await
        {
            self.set_audio_ready(false);
        }
    }

    pub async fn recover(&mut self, wake: bool) {
        if self.worker.is_none() && (!self.idle || wake) {
            self.idle = false;
            eprintln!("Restarting the speech worker for subsequent requests");
            if self.load().await.is_err() {
                eprintln!("Speech worker restart failed");
                return;
            }
        }
        if self.audio_ready != Some(true) {
            self.check_output().await;
        }
    }

    fn log(&self, id: &str, failure: Failure) {
        let line = format!(
            "{} job={id} error={failure:?} {}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            failure.detail()
        );
        eprintln!("{line}");
        let append = || -> std::io::Result<()> {
            let path = self.log_dir.join("errors.log");
            if path.metadata().is_ok_and(|m| m.len() >= 1024 * 1024) {
                fs::rename(&path, self.log_dir.join("errors.log.1"))?;
            }
            let new = path.symlink_metadata().is_err();
            let mut file = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .open(&path)?;
            writeln!(file, "{line}")?;
            crate::setup::written(&path, crate::setup::Kind::Log, new);
            Ok(())
        };
        if append().is_err() {
            eprintln!("Failed to write private error log");
        }
    }

    pub async fn process(&mut self, input: Result<Resolved, Failure>, mut progress: Progress<'_>) {
        let mut timing = Timing::default();
        let result = match input {
            Err(problem) => Err(problem),
            Ok(speech) => self.speak(&speech, &mut progress, &mut timing).await,
        };
        let mut playback_ok = true;
        if let Err(problem) = result {
            self.log(progress.id, problem);
            progress.update(|job| job.error = Some(problem));
            if problem == Failure::SynthesisFailed {
                if self.worker.as_mut().is_some_and(|worker| !worker.alive()) {
                    progress.update(|job| job.diagnostic = Some("worker_exited"));
                }
                self.shutdown().await;
                progress.status(self.status());
            }
            if problem == Failure::PlaybackFailed {
                playback_ok = false;
            } else {
                // Cached bytes only. Never send a failed diagnostic back to the model.
                let announcement = self
                    .cache
                    .as_ref()
                    .expect("initialized before admission")
                    .announcement(problem);
                let mut player = self.player(timing.start, progress.playback);
                progress.update(|job| job.state = Phase::Playing);
                let start = Instant::now();
                playback_ok = send(&mut player, &mut progress, &announcement).is_ok()
                    && self.drain(player, &progress, "error").await.is_ok();
                timing.playback += ms(start);
                if !playback_ok {
                    self.log(progress.id, Failure::PlaybackFailed);
                }
            }
        }
        if !playback_ok {
            self.set_audio_ready(false);
            progress.status(self.status());
        }
        progress.update(|job| job.synthesis_ms = Some(timing.synthesis));
        progress.finish(timing.playback, playback_ok).await;
    }

    fn player(&self, start: Instant, playback: Playback) -> Option<Player> {
        if matches!(playback, Playback::Client | Playback::File) {
            None
        } else if self.isolated.is_some() {
            Some(Player::isolated(start))
        } else {
            Some(Player::new(None))
        }
    }

    async fn drain(
        &self,
        player: Option<Player>,
        progress: &Progress<'_>,
        part: &str,
    ) -> Result<()> {
        let Some(player) = player else { return Ok(()) };
        if let Some(probe) = player.finish().await? {
            progress.update(|job| {
                job.pipewire_ms.get_or_insert(probe.onset_ms);
                *job.pipewire_xruns.get_or_insert(0) += probe.xruns;
            });
            if let Some(dir) = &self.isolated {
                let path = dir.join(format!("{}-{part}.wav", progress.id));
                Clip {
                    pcm: probe.recording,
                    ..Clip::default()
                }
                .save(&path)?;
            }
        }
        Ok(())
    }

    async fn speak(
        &self,
        request: &Resolved,
        progress: &mut Progress<'_>,
        timing: &mut Timing,
    ) -> Result<(), Failure> {
        let speech = &request.speech;
        let Some(worker) = self.worker.as_ref() else {
            progress.update(|job| job.diagnostic = Some("worker_unavailable"));
            return Err(Failure::SynthesisFailed);
        };
        for (index, part) in crate::delivery::segments(&speech.text)
            .into_iter()
            .enumerate()
        {
            if index > 0 && !progress.flush().await {
                // Progress::finish records a disconnected client as a playback
                // failure without taking the desktop's PipeWire sink offline.
                break;
            }
            let plan = self.voices.plan(request, part, index == 0);
            let mut player = self.player(timing.start, progress.playback);
            let mut playing = None;
            let mut failed_output = false;
            let mut pending = Vec::new();
            let synthesis = Instant::now();
            let result = worker
                .render(plan, 42, |bytes| {
                    // Do not send empty/silent output to PipeWire. Once a playable
                    // buffer is available, inference and playback proceed together.
                    if playing.is_none() {
                        if pending.is_empty() {
                            progress.update(|job| {
                                job.first_pcm_ms.get_or_insert(ms(timing.start));
                            });
                        }
                        pending.extend_from_slice(bytes);
                        if pending.len() < audio::PREBUFFER_MS * audio::BYTES_PER_MS
                            || audio::onset(&pending).is_none()
                        {
                            return Ok(());
                        }
                        playing = Some(Instant::now());
                        progress.update(|job| job.state = Phase::Playing);
                    }
                    let sent = send(
                        &mut player,
                        progress,
                        if pending.is_empty() { bytes } else { &pending },
                    );
                    pending.clear();
                    failed_output = sent.is_err();
                    sent
                })
                .await;
            timing.synthesis += ms(synthesis);
            if let Err(error) = result {
                let diagnostic = if failed_output {
                    "server_playback_failed"
                } else {
                    crate::engine::diagnostic(&error)
                };
                progress.update(|job| job.diagnostic = Some(diagnostic));
                if let Some(player) = player {
                    player.cancel().await;
                }
                if let Some(start) = playing {
                    timing.playback += ms(start);
                }
                return Err(if failed_output {
                    Failure::PlaybackFailed
                } else {
                    Failure::SynthesisFailed
                });
            }
            let start = match playing {
                Some(start) => start,
                None => {
                    // A complete but unusually short valid utterance.
                    progress.update(|job| job.state = Phase::Playing);
                    send(&mut player, progress, &pending).map_err(|_| Failure::PlaybackFailed)?;
                    Instant::now()
                }
            };
            progress.update(|job| job.synthesis_ms = Some(timing.synthesis));
            let played = self.drain(player, progress, &(index + 1).to_string()).await;
            timing.playback += ms(start);
            played.map_err(|_| {
                progress.update(|j| j.diagnostic = Some("server_playback_failed"));
                Failure::PlaybackFailed
            })?;
        }
        Ok(())
    }
}

fn send(player: &mut Option<Player>, progress: &mut Progress<'_>, bytes: &[u8]) -> Result<()> {
    let adjusted = audio::adjust(bytes, progress.volume);
    let bytes = adjusted.as_ref();
    if let Some(stream) = &mut progress.stream {
        stream.push(bytes);
    }
    if let Some(player) = player {
        player.push(bytes)?;
    }
    Ok(())
}

struct Timing {
    start: Instant,
    synthesis: f64,
    playback: f64,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            start: Instant::now(),
            synthesis: 0.,
            playback: 0.,
        }
    }
}

fn ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.
}

#[cfg(test)]
mod tests {
    use crate::delivery::segments;

    #[test]
    fn long_messages_keep_japanese_punctuation_and_utf8_boundaries() {
        let sentence = "ビルドが完了しました。";
        let text = sentence.repeat(30);
        let split = segments(&text);
        assert!(split.len() > 1);
        assert!(split.iter().all(|part| part.ends_with('。')));
        assert_eq!(split.concat(), text);
        assert_eq!(segments(&"語".repeat(500)).concat(), "語".repeat(500));
        assert_eq!(
            segments("All twelve tests passed."),
            ["All twelve tests passed."]
        );
    }
}
