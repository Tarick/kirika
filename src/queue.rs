//! Bounded priority queue, serial dispatch and a separate ring of completed jobs.
use crate::{
    audio::BYTES_PER_MS,
    delivery::Delivery,
    live::Live,
    protocol::Playback,
    registry::{Registry, Resolved},
    speech::Priority,
    stream::AudioStream,
    voices::VoiceList,
};
use axum::body::Body;
use clap::{Args, ValueEnum};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{Notify, mpsc, oneshot},
    time::{Instant, sleep, timeout},
};

const HISTORY: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    MalformedJson,
    InvalidRequest,
    UnknownVoice,
    UnsupportedControl,
    UnsupportedLanguage,
    MissingUnidic,
    MissingMecab,
    InvalidText,
    SynthesisFailed,
    PlaybackFailed,
    Cancelled,
    Expired,
}

impl Failure {
    pub fn detail(self) -> &'static str {
        match self {
            Self::MalformedJson => "The request contains invalid JSON.",
            Self::InvalidRequest => "Check the text and speech settings in your request.",
            Self::MissingUnidic => {
                "Japanese needs the multilingual Kokoro model with UniDic. Run kirika setup --add-language ja on the server."
            }
            Self::MissingMecab => {
                "Japanese needs MeCab. Run kirika setup --add-language ja on the server or install libmecab2."
            }
            Self::UnsupportedLanguage => "This model does not support the requested language.",
            Self::UnsupportedControl => {
                "This voice or model cannot apply the requested delivery. Qwen Base needs a matching emotional reference."
            }
            Self::UnknownVoice => "Choose a voice from the list of available voices.",
            Self::InvalidText => "Send non-empty plain text without model control tags.",
            Self::SynthesisFailed => "The speech engine is unavailable.",
            Self::Cancelled => "Notification cancelled.",
            Self::Expired => "Notification expired before dispatch.",
            Self::PlaybackFailed => "The audio output is unavailable.",
        }
    }

    fn alert(self) -> String {
        format!("I cannot recognize the text. {}", self.detail())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Queued,
    Synthesizing,
    Playing,
    Played,
    Streamed,
    Failed,
    Cancelled,
    Expired,
}

#[derive(Clone, Debug, Serialize)]
pub struct Job {
    pub id: String,
    pub playback: Playback,
    pub state: Phase,
    pub error: Option<Failure>,
    pub fallback_played: bool,
    pub diagnostic: Option<&'static str>,
    pub priority: Priority,
    pub position: Option<usize>,
    pub estimated_wait_ms: Option<u64>,
    pub queue_wait_ms: Option<f64>,
    pub synthesis_ms: Option<f64>,
    pub playback_ms: Option<f64>,
    pub first_pcm_ms: Option<f64>,
    pub pipewire_ms: Option<f64>,
    pub pipewire_xruns: Option<u64>,
}

#[derive(Clone, Serialize)]
pub struct Readiness {
    pub mode: &'static str,
    pub model: &'static str,
    pub voice: &'static str,
    pub fallback_cache: &'static str,
    pub audio: &'static str,
    #[serde(flatten)]
    pub runtime: serde_json::Value,
}

impl Readiness {
    fn available(&self, playback: Playback) -> bool {
        (matches!(playback, Playback::Client | Playback::File)
            || matches!(self.audio, "ready" | "simulated"))
            && [self.model, self.voice, self.fallback_cache]
                .iter()
                .all(|s| matches!(*s, "ready" | "simulated" | "idle"))
    }
}

pub enum Pipeline {
    Simulated {
        simulation: Simulation,
        headless: bool,
    },
    Live(Box<Live>),
}

pub struct Consumer {
    receiver: mpsc::Receiver<()>,
    pub idle_unload: Option<Duration>,
    book: Arc<Mutex<Book>>,
}

pub struct Receipt {
    pub job: Job,
    pub replayed: bool,
    pub audio: Option<Body>,
}

#[derive(Debug, PartialEq)]
pub enum Rejected {
    Conflict,
    Full,
    Unavailable,
    Muted,
    QuietHours,
}

// Retain only a fingerprint for retry comparison. Text lives on the work item.
pub type RetryKey = (String, [u8; 32]);

struct Record {
    job: Job,
    retry: Option<RetryKey>,
}

struct Book {
    status: Readiness,
    instance: u64,
    sequence: u64,
    records: VecDeque<Record>,
    pending: VecDeque<Work>,
    expiry_changed: Arc<Notify>,
    active: Option<Active>,
    capacity: usize,
    average_ms: Option<f64>,
    delivery: Arc<Delivery>,
    mute: Option<Mute>,
    warmup: bool,
    // Only the active job can be waiting for the client's player.
    confirmation: Option<oneshot::Sender<Confirmation>>,
}

struct Active {
    id: String,
    started: Instant,
    cancel: oneshot::Sender<()>,
}

enum Mute {
    Indefinite,
    Until(Instant),
}

struct Confirmation {
    played: bool,
    diagnostic: Option<&'static str>,
    reply: oneshot::Sender<Job>,
}

struct Work {
    id: String,
    accepted: Instant,
    expires: Option<Instant>,
    urgent: bool,
    input: Result<Resolved, Failure>,
    playback: Playback,
    stream: Option<AudioStream>,
}

#[derive(Clone)]
pub struct Queue {
    sender: mpsc::Sender<()>,
    pub delivery: Arc<Delivery>,
    book: Arc<Mutex<Book>>,
    pub catalog: Arc<Registry>,
}

impl Queue {
    #[cfg(test)]
    pub fn new(capacity: usize, pipeline: &Pipeline) -> anyhow::Result<(Self, Consumer)> {
        Self::configured(capacity, pipeline, Delivery::default())
    }

    pub fn configured(
        capacity: usize,
        pipeline: &Pipeline,
        delivery: Delivery,
    ) -> anyhow::Result<(Self, Consumer)> {
        let delivery = Arc::new(delivery);
        // The channel carries wakeups only. Pending work stays under the same
        // lock as the job records so cancellations immediately reclaim capacity.
        let (sender, receiver) = mpsc::channel(1);
        let status = match pipeline {
            Pipeline::Simulated { headless, .. } => Readiness {
                mode: "simulated",
                model: "simulated",
                voice: "simulated",
                fallback_cache: "simulated",
                audio: if *headless { "disabled" } else { "simulated" },
                runtime: serde_json::json!({}),
            },
            Pipeline::Live(live) => live.status(),
        };
        let catalog = match pipeline {
            Pipeline::Simulated { .. } => Arc::new(Registry::simulated(VoiceList {
                adapter: crate::voices::Adapter::Higgs,
                variants: Default::default(),
                default_voice: "test".into(),
                languages: Default::default(),
                language_voices: Default::default(),
                unavailable: Default::default(),
                voices: vec!["kirika".into(), "test".into()],
            })),
            Pipeline::Live(live) => live.voices.clone(),
        };
        let queue = Self {
            sender,
            catalog,
            delivery: delivery.clone(),
            book: Arc::new(Mutex::new(Book {
                status,
                instance: getrandom::u64()?,
                sequence: 0,
                records: VecDeque::new(),
                pending: VecDeque::new(),
                expiry_changed: Arc::new(Notify::new()),
                active: None,
                capacity,
                average_ms: None,
                delivery,
                mute: None,
                warmup: false,
                confirmation: None,
            })),
        };
        let book = queue.book.clone();
        Ok((
            queue,
            Consumer {
                receiver,
                book,
                idle_unload: None,
            },
        ))
    }

    pub fn readiness(&self) -> (bool, Value) {
        let mut book = self.book.lock().unwrap();
        book.expire();
        let running = !self.sender.is_closed();
        let server = running && book.status.available(Playback::Server);
        let client = running && book.status.available(Playback::Client);
        let ready = if book.status.audio == "disabled" {
            client
        } else {
            server
        };
        let mut response = json!(book.status);
        response["ready"] = json!(ready);
        response["destinations"] = json!({
            "server": server, "client": client, "both": server && client, "file": client,
        });
        book.add_summary(&mut response);
        (ready, response)
    }

    pub fn warmup(&self) {
        self.book.lock().unwrap().warmup = true;
        let _ = self.sender.try_send(());
    }

    pub fn snapshot(&self) -> Value {
        let mut book = self.book.lock().unwrap();
        book.expire();
        let pending: Vec<_> = book
            .pending
            .iter()
            .map(|w| book.lookup(&w.id).unwrap())
            .collect();
        let active = book.active.as_ref().and_then(|a| book.lookup(&a.id));
        let mut response = json!({"active":active,"pending":pending});
        book.add_summary(&mut response);
        response
    }

    pub fn cancel(&self, id: &str) -> Option<Job> {
        let mut book = self.book.lock().unwrap();
        book.expire();
        book.cancel(id, Phase::Cancelled, "requested");
        book.lookup(id)
    }

    pub fn stop(&self) -> usize {
        self.book.lock().unwrap().stop(false)
    }

    pub fn mute(&self, muted: bool, seconds: Option<u64>) {
        let mut book = self.book.lock().unwrap();
        book.mute = muted.then(|| {
            seconds.map_or(Mute::Indefinite, |s| {
                Mute::Until(Instant::now() + Duration::from_secs(s))
            })
        });
        if muted {
            book.stop(true);
        }
    }

    pub fn status(&self) -> Readiness {
        self.book.lock().unwrap().status.clone()
    }

    pub fn mode(&self) -> &'static str {
        self.book.lock().unwrap().status.mode
    }

    pub fn lookup(&self, id: &str) -> Option<Job> {
        let mut book = self.book.lock().unwrap();
        book.expire();
        book.lookup(id)
    }

    pub async fn confirm(
        &self,
        id: &str,
        played: bool,
        diagnostic: Option<&'static str>,
    ) -> Option<Job> {
        let sender = {
            let mut book = self.book.lock().unwrap();
            if book.active.as_ref()?.id != id {
                return None;
            }
            book.confirmation.take()?
        };
        let (reply, result) = oneshot::channel();
        sender
            .send(Confirmation {
                played,
                diagnostic,
                reply,
            })
            .ok()?;
        result.await.ok()
    }

    pub fn submit(
        &self,
        input: Result<Resolved, Failure>,
        retry: Option<RetryKey>,
        playback: Playback,
        confirm: bool,
    ) -> Result<Receipt, Rejected> {
        // Keep lookup, reservation, registration and send atomic across callers.
        // A retry can still find its original job when there are no free slots.
        let mut book = self.book.lock().unwrap();
        book.expire();
        if let Some((key, fingerprint)) = &retry
            && let Some((job, previous)) = book.records.iter().find_map(|record| {
                let (saved, previous) = record.retry.as_ref()?;
                (saved == key).then_some((&record.job, previous))
            })
        {
            if previous != fingerprint || job.playback != playback {
                return Err(Rejected::Conflict);
            }
            return Ok(Receipt {
                job: book.lookup(&job.id).unwrap(),
                replayed: true,
                audio: None,
            });
        }
        let speech = input.as_ref().ok().map(|r| &r.speech);
        let priority = speech.and_then(|s| s.priority).unwrap_or(Priority::Normal);
        let urgent = priority == Priority::Urgent;
        if playback != Playback::File {
            if book.muted() {
                return Err(Rejected::Muted);
            }
            if !urgent && book.delivery.quiet() {
                return Err(Rejected::QuietHours);
            }
        }
        if self.sender.is_closed() || !book.status.available(playback) {
            return Err(Rejected::Unavailable);
        }
        if let Some(group) = speech.and_then(|s| s.group.as_deref()) {
            let previous = book
                .pending
                .iter()
                .find(|w| {
                    w.playback == playback
                        && w.input
                            .as_ref()
                            .is_ok_and(|s| s.speech.group.as_deref() == Some(group))
                })
                .map(|w| w.id.clone());
            if let Some(id) = previous {
                book.cancel(&id, Phase::Cancelled, "superseded");
            }
        }
        if book.pending.len() >= book.capacity {
            return Err(Rejected::Full);
        }
        let accepted = Instant::now();
        let expires = speech
            .and_then(|s| s.expires_in)
            .map(|s| accepted + Duration::from_secs(s));
        if expires.is_some() {
            book.expiry_changed.notify_one();
        }
        book.sequence += 1;
        let job = Job {
            id: format!("{:016x}-{}", book.instance, book.sequence),
            playback,
            state: Phase::Queued,
            error: input.as_ref().err().copied(),
            fallback_played: false,
            priority,
            diagnostic: None,
            position: None,
            estimated_wait_ms: None,
            queue_wait_ms: None,
            synthesis_ms: None,
            playback_ms: None,
            first_pcm_ms: None,
            pipewire_ms: None,
            pipewire_xruns: None,
        };
        book.records.push_back(Record {
            job: job.clone(),
            retry,
        });
        let (stream, audio) = if playback != Playback::Server {
            let (stream, body) = AudioStream::new(confirm);
            (Some(stream), Some(body))
        } else {
            (None, None)
        };
        let index = if urgent {
            book.pending.partition_point(|w| w.urgent)
        } else {
            book.pending.len()
        };
        book.pending.insert(
            index,
            Work {
                id: job.id.clone(),
                accepted,
                expires,
                urgent,
                input,
                playback,
                stream,
            },
        );
        let _ = self.sender.try_send(());
        Ok(Receipt {
            job: book.lookup(&job.id).unwrap(),
            replayed: false,
            audio,
        })
    }
}

pub struct Progress<'a> {
    pub id: &'a str,
    pub playback: Playback,
    pub stream: Option<AudioStream>,
    pub volume: Option<u16>,
    book: &'a Mutex<Book>,
}

impl Progress<'_> {
    pub fn update(&self, change: impl FnOnce(&mut Job)) {
        change(self.book.lock().unwrap().job_mut(self.id));
    }

    pub fn status(&self, status: Readiness) {
        self.book.lock().unwrap().status = status;
    }

    pub async fn flush(&mut self) -> bool {
        if let Some(stream) = &self.stream
            && !stream.flush().await
        {
            self.update(|j| j.diagnostic = Some("stream_interrupted"));
            self.stream = None;
        }
        self.playback == Playback::Server || self.stream.is_some()
    }

    pub async fn finish(mut self, mut elapsed_ms: f64, mut played: bool) {
        let mut reply = None;
        let mut confirmed = true;
        let start = Instant::now();
        played &= self.flush().await;
        if let Some(stream) = self.stream.take() {
            confirmed = stream.confirm;
            // Register before sending EOF. A fast client may acknowledge immediately.
            let (tx, rx) = oneshot::channel();
            if confirmed {
                self.book.lock().unwrap().confirmation = Some(tx);
            }
            let deadline = stream.confirmation_timeout();
            if !stream.end() {
                played = false;
            } else if confirmed {
                match timeout(deadline, rx).await {
                    Ok(Ok(ack)) => {
                        if !ack.played {
                            self.update(|j| {
                                j.diagnostic =
                                    Some(ack.diagnostic.unwrap_or("client_playback_failed"))
                            });
                        }
                        played &= ack.played;
                        reply = Some(ack.reply);
                    }
                    _ => {
                        played = false;
                        self.update(|j| j.diagnostic = Some("confirmation_timeout"));
                    }
                }
            }
        }
        elapsed_ms += millis(start.elapsed());
        let job = self
            .book
            .lock()
            .unwrap()
            .finish(self.id, elapsed_ms, played, confirmed);
        if let Some(reply) = reply {
            let _ = reply.send(job);
        }
    }
}

impl Consumer {
    pub async fn run(mut self, pipeline: &mut Pipeline) -> anyhow::Result<()> {
        let book = self.book.clone();
        // Expiration must also release a waiting HTTP stream during another job.
        let expiry = async {
            let changed = book.lock().unwrap().expiry_changed.clone();
            loop {
                let next = {
                    let mut book = book.lock().unwrap();
                    book.expire();
                    book.pending.iter().filter_map(|work| work.expires).min()
                };
                if let Some(deadline) = next {
                    tokio::select! {
                        _ = changed.notified() => {},
                        _ = tokio::time::sleep_until(deadline) => {},
                    }
                } else {
                    changed.notified().await;
                }
            }
        };
        tokio::select! {
            result = self.dispatch(pipeline) => result,
            _ = expiry => unreachable!(),
        }
    }

    async fn dispatch(&mut self, pipeline: &mut Pipeline) -> anyhow::Result<()> {
        if let Pipeline::Live(live) = pipeline {
            live.start().await?;
            self.book.lock().unwrap().status = live.status();
        }
        let mut last_use = Instant::now();
        let period = Duration::from_secs(2);
        let mut check = last_use + period;
        loop {
            let mut deadline = check;
            if let Pipeline::Live(live) = pipeline {
                let (warm, pending) = {
                    let mut book = self.book.lock().unwrap();
                    book.expire();
                    (std::mem::take(&mut book.warmup), !book.pending.is_empty())
                };
                let due = Instant::now() >= check;
                // Recovery has its own deadline. Work arriving before it must
                // neither postpone a probe nor run against a missing worker.
                if due || warm || (pending && !live.loaded()) {
                    if due || warm {
                        live.check().await;
                    }
                    self.book.lock().unwrap().status = live.status();
                    live.recover(warm || pending).await;
                    self.book.lock().unwrap().status = live.status();
                    check = Instant::now() + period;
                    if warm {
                        last_use = Instant::now();
                    }
                }
                // No demand was observed before the asynchronous device probe.
                // If work arrived during the probe, evaluate wakeup again.
                if !pending && !self.book.lock().unwrap().pending.is_empty() {
                    continue;
                }
                deadline = check;
                if let Some(delay) = self.idle_unload
                    && live.loaded()
                    && !pending
                {
                    if last_use.elapsed() >= delay {
                        live.unload().await;
                        self.book.lock().unwrap().status = live.status();
                        // A request can arrive while the old worker is exiting.
                        // Recheck demand before dispatching to the cold worker.
                        continue;
                    } else {
                        deadline = deadline.min(last_use + delay);
                    }
                }
            }
            let next = self.book.lock().unwrap().take_next();
            let Some((work, mut cancelled)) = next else {
                tokio::select! {
                    msg = self.receiver.recv() => if msg.is_none() { return Ok(()) },
                    _ = tokio::time::sleep_until(deadline), if matches!(pipeline, Pipeline::Live(_)) => {},
                }
                continue;
            };
            let progress = Progress {
                id: &work.id,
                playback: work.playback,
                stream: work.stream,
                book: &self.book,
                volume: work
                    .input
                    .as_ref()
                    .ok()
                    .and_then(|s| s.speech.volume)
                    .or_else(|| self.book.lock().unwrap().delivery.volume),
            };
            if progress.stream.as_ref().is_some_and(AudioStream::closed) {
                progress.finish(0., false).await;
                continue;
            }
            let interrupted = tokio::select! {
                biased;
                _ = &mut cancelled => true,
                _ = async {
                    match pipeline {
                        Pipeline::Simulated { simulation, .. } => simulation.process(work.input, progress).await,
                        Pipeline::Live(live) => live.process(work.input, progress).await,
                    }
                } => false,
            };
            if interrupted && let Pipeline::Live(live) = pipeline {
                // Dropping the request does not guarantee a native worker stops
                // generation. Reap it and restart immediately, keeping the queue
                // open for follow-up notifications during the restart.
                live.shutdown().await;
                live.recover(true).await;
                self.book.lock().unwrap().status = live.status();
            }
            last_use = Instant::now();
        }
    }
}

impl Book {
    fn add_summary(&self, response: &mut Value) {
        response["capacity"] = json!(self.capacity);
        response["depth"] = json!(self.pending.len());
        response["estimated_wait_ms"] = json!(self.estimate(self.pending.len()));
        response["muted"] = json!(self.muted());
        response["mute_remaining_ms"] = match self.mute {
            Some(Mute::Until(end)) => {
                json!(end.saturating_duration_since(Instant::now()).as_millis())
            }
            _ => Value::Null,
        };
        response["quiet_hours"] = json!(self.delivery.quiet());
        response["profiles"] = json!(self.delivery.profile_names());
    }

    fn muted(&self) -> bool {
        match self.mute {
            None => false,
            Some(Mute::Indefinite) => true,
            Some(Mute::Until(t)) => Instant::now() < t,
        }
    }

    fn estimate(&self, ahead: usize) -> Option<u64> {
        if self.active.is_none() && ahead == 0 {
            return Some(0);
        }
        let avg = self.average_ms?;
        let remaining = self
            .active
            .as_ref()
            .map_or(0., |a| (avg - millis(a.started.elapsed())).max(0.));
        Some((remaining + avg * ahead as f64).round() as u64)
    }

    fn lookup(&self, id: &str) -> Option<Job> {
        let mut job = self.records.iter().find(|r| r.job.id == id)?.job.clone();
        if let Some(index) = self.pending.iter().position(|w| w.id == id) {
            job.position = Some(index + 1);
            job.estimated_wait_ms = self.estimate(index);
        }
        Some(job)
    }

    fn job_mut(&mut self, id: &str) -> &mut Job {
        &mut self
            .records
            .iter_mut()
            .find(|r| r.job.id == id)
            .expect("admitted job")
            .job
    }

    fn expire(&mut self) {
        let now = Instant::now();
        while let Some(w) = self
            .pending
            .iter()
            .find(|w| w.expires.is_some_and(|t| now >= t))
        {
            let id = w.id.clone();
            self.cancel(&id, Phase::Expired, "expired");
        }
    }

    fn stop(&mut self, muting: bool) -> usize {
        let ids: Vec<_> = self
            .records
            .iter()
            .filter(|r| {
                matches!(
                    r.job.state,
                    Phase::Queued | Phase::Synthesizing | Phase::Playing
                ) && (!muting || r.job.playback != Playback::File)
            })
            .map(|r| r.job.id.clone())
            .collect();
        for id in &ids {
            self.cancel(
                id,
                Phase::Cancelled,
                if muting { "muted" } else { "stopped" },
            );
        }
        ids.len()
    }

    fn cancel(&mut self, id: &str, phase: Phase, reason: &'static str) {
        if let Some(i) = self.pending.iter().position(|w| w.id == id) {
            let work = self.pending.remove(i).unwrap();
            self.job_mut(id).queue_wait_ms = Some(millis(work.accepted.elapsed()));
            if let Some(stream) = work.stream {
                stream.end();
            }
        } else if self.active.as_ref().is_some_and(|active| active.id == id) {
            self.confirmation = None;
            let _ = self.active.take().unwrap().cancel.send(());
        } else {
            return;
        }
        let job = self.job_mut(id);
        job.state = phase;
        job.error = Some(if phase == Phase::Expired {
            Failure::Expired
        } else {
            Failure::Cancelled
        });
        job.diagnostic = Some(reason);
        self.archive(id);
    }

    fn take_next(&mut self) -> Option<(Work, oneshot::Receiver<()>)> {
        self.expire();
        while let Some(work) = self.pending.front() {
            if work.urgent || work.playback == Playback::File || !self.delivery.quiet() {
                break;
            }
            let id = work.id.clone();
            self.cancel(&id, Phase::Cancelled, "quiet_hours");
        }
        let work = self.pending.pop_front()?;
        let (cancel, rx) = oneshot::channel();
        self.active = Some(Active {
            id: work.id.clone(),
            started: Instant::now(),
            cancel,
        });
        let job = self.job_mut(&work.id);
        job.queue_wait_ms = Some(millis(work.accepted.elapsed()));
        job.state = Phase::Synthesizing;
        Some((work, rx))
    }

    // Completed jobs move to the tail in completion order regardless of priority.
    fn archive(&mut self, id: &str) {
        let index = self.records.iter().position(|r| r.job.id == id).unwrap();
        let record = self.records.remove(index).unwrap();
        self.records.push_back(record);
        if self.records.len() > HISTORY + self.pending.len() + usize::from(self.active.is_some()) {
            let first = self
                .records
                .iter()
                .position(|r| {
                    !matches!(
                        r.job.state,
                        Phase::Queued | Phase::Synthesizing | Phase::Playing
                    )
                })
                .unwrap();
            self.records.remove(first);
        }
    }

    fn finish(&mut self, id: &str, elapsed_ms: f64, played: bool, confirmed: bool) -> Job {
        self.confirmation = None;
        let active = self.active.take().unwrap();
        debug_assert_eq!(active.id, id);
        let duration = millis(active.started.elapsed());
        self.average_ms = Some(
            self.average_ms
                .map_or(duration, |old| old * 0.8 + duration * 0.2),
        );
        let job = self.job_mut(id);
        job.playback_ms = Some(elapsed_ms);
        if !played {
            job.error = Some(Failure::PlaybackFailed);
            job.diagnostic.get_or_insert("playback_failed");
        }
        job.fallback_played = played && confirmed && job.error.is_some();
        job.state = if job.error.is_some() {
            Phase::Failed
        } else if !confirmed {
            Phase::Streamed
        } else {
            Phase::Played
        };
        let result = job.clone();
        self.archive(id);
        result
    }
}

#[derive(Clone, Copy, ValueEnum, PartialEq)]
pub enum Stage {
    Synthesis,
    Playback,
}

#[derive(Args, Clone, Copy)]
pub struct Simulation {
    /// Simulated latency before a notification is ready for playback.
    #[arg(long, default_value_t = 150, value_parser = clap::value_parser!(u64).range(1..=60000))]
    pub synthesis_ms: u64,
    /// Simulated time to drain one message or error announcement.
    #[arg(long, default_value_t = 350, value_parser = clap::value_parser!(u64).range(1..=60000))]
    pub playback_ms: u64,
    /// Inject an error in this stage for each notification.
    #[arg(long, value_enum)]
    pub simulate_failure: Option<Stage>,
}

fn millis(elapsed: Duration) -> f64 {
    elapsed.as_secs_f64() * 1000.
}

impl Simulation {
    async fn synthesize(&self, text: String) -> Result<String, Failure> {
        sleep(Duration::from_millis(self.synthesis_ms)).await;
        if self.simulate_failure == Some(Stage::Synthesis) {
            Err(Failure::SynthesisFailed)
        } else {
            Ok(text)
        }
    }

    async fn play(&self, _utterance: &str) -> bool {
        sleep(Duration::from_millis(self.playback_ms)).await;
        self.simulate_failure != Some(Stage::Playback)
    }

    async fn process(&self, input: Result<Resolved, Failure>, mut progress: Progress<'_>) {
        let started = Instant::now();
        let result = match input {
            Ok(Resolved { speech, .. }) => self.synthesize(speech.prompt(&speech.text, true)).await,
            Err(problem) => Err(problem), // Pre-recorded alerts bypass inference.
        };
        let playback = Instant::now();
        progress.update(|job| {
            job.synthesis_ms = Some(millis(playback - started));
            job.error = result.as_ref().err().copied();
            job.state = Phase::Playing;
        });
        let utterance = result.unwrap_or_else(|problem| {
            eprintln!("job={} error={problem:?} {}", progress.id, problem.detail());
            problem.alert()
        });
        // Exercise the same streaming and acknowledgement path with silent PCM.
        if let Some(stream) = &mut progress.stream {
            stream.push(&vec![0; self.playback_ms as usize * BYTES_PER_MS]);
        }
        let played = self.play(&utterance).await;
        if !played {
            eprintln!("job={} error=playback_failed", progress.id);
        }
        progress.finish(millis(playback.elapsed()), played).await;
    }
}
