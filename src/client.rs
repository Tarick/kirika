//! The CLI and stdio adapter share a fixed HTTP destination and a reloadable token.
use crate::{
    cli::{Format, output},
    private_dir, process,
    protocol::{
        ACK_HEADER, DEFAULT_PORT, DRAIN_TIMEOUT, IDEMPOTENCY_KEY, JOB_HEADER, PCM_ARGS, PCM_TYPE,
        PLAYBACK_HEADER, Playback, valid_event_id, valid_job_id,
    },
    speech::{Speech, VoiceSelection},
    token, xdg,
};
use anyhow::{Context, Result, ensure};
use clap::ValueEnum;
use http::uri::Authority;
use reqwest::{StatusCode, Url, redirect};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    env, fmt, fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncWriteExt, time::timeout};

pub enum RequestKind {
    Notify {
        speech: Speech,
        event_id: Option<String>,
        wait: bool,
        output: Option<PathBuf>,
    },
    Queue,
    Cancel(String),
    Stop,
    Mute(Option<u64>),
    Unmute,
    Warmup,
    Status(Option<String>),
    Voices,
    VoiceCapabilities(VoiceSelection),
}

// Validate the raw authority before URL normalization. No userinfo, path,
// query, or fragment can influence where the token or the job text is sent.
fn endpoint(address: &str, port: Option<u16>) -> Result<Url> {
    let (scheme, host, default_port) = match address.split_once("://") {
        Some((scheme, host)) if scheme.eq_ignore_ascii_case("https") => ("https", host, 443),
        Some((scheme, host)) if scheme.eq_ignore_ascii_case("http") => ("http", host, 80),
        Some(_) => anyhow::bail!("Kirika server URL must use http or https"),
        None => ("http", address, DEFAULT_PORT),
    };
    let host = host.strip_suffix('/').unwrap_or(host);
    let authority: Authority = host
        .parse()
        .context("expected a Kirika hostname or IP with an optional port")?;
    ensure!(
        !host.contains('@') && !host.ends_with(':'),
        "invalid Kirika server address. Use --token-file for authentication"
    );
    let mut base =
        Url::parse(&format!("{scheme}://{host}")).context("invalid Kirika server address")?;
    ensure!(
        !matches!(base.host_str(), None | Some("0.0.0.0" | "[::]")),
        "use the desktop's hostname or IP address, not a wildcard bind address"
    );
    let port = port.or(authority.port_u16()).unwrap_or(default_port);
    ensure!(port != 0, "client port must be nonzero");
    base.set_port(Some(port))
        .map_err(|_| anyhow::anyhow!("invalid Kirika server port"))?;
    Ok(base)
}

pub(crate) const SETTINGS_FILE: &str = "client.json";

#[derive(clap::Args, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    /// Save an HTTP destination, including the port if needed.
    #[arg(long, value_name = "HOST[:PORT] or URL")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    /// Save the path to the private token file.
    #[arg(long, value_name = "PATH")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_file: Option<PathBuf>,
    /// Save the playback destination for HTTP speech.
    #[arg(long, value_enum)]
    #[serde(skip_serializing_if = "Option::is_none")]
    playback: Option<Playback>,
}

impl Settings {
    pub fn is_empty(&self) -> bool {
        self.server.is_none() && self.token_file.is_none() && self.playback.is_none()
    }

    fn validate(&self) -> Result<()> {
        if let Some(address) = &self.server {
            endpoint(address, None)?;
        }
        if let Some(path) = &self.token_file {
            ensure!(path.is_absolute(), "expected an absolute token_file path");
        }
        Ok(())
    }

    pub(crate) fn load(path: &Path) -> Result<Self> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
        };
        let settings: Self = serde_json::from_slice(&bytes).map_err(|e| {
            anyhow::anyhow!(
                "invalid client settings in {} at line {}, column {}. Check server, token_file and playback",
                path.display(), e.line(), e.column()
            )
        })?;
        settings
            .validate()
            .with_context(|| format!("invalid client settings in {}", path.display()))?;
        Ok(settings)
    }
}

// Only explicit updates are persisted. Neither the environment nor the credential
// contents should become part of the settings file.
pub fn configure(updates: &Settings, reset: bool) -> Result<()> {
    let dir = xdg("XDG_CONFIG_HOME", ".config")?;
    let path = dir.join(SETTINGS_FILE);
    if reset {
        return crate::setup::reset_client_settings(&path);
    }
    let mut settings = Settings::load(&path)?;
    if updates.is_empty() {
        println!("{}", serde_json::to_string_pretty(&settings)?);
        return Ok(());
    }
    if updates.server.is_some() {
        settings.server.clone_from(&updates.server);
    }
    if updates.playback.is_some() {
        settings.playback = updates.playback;
    }
    if let Some(file) = &updates.token_file {
        ensure!(!file.as_os_str().is_empty(), "empty --token-file");
        settings.token_file = Some(std::path::absolute(file)?);
    }
    settings.validate()?;
    private_dir(&dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
    writeln!(tmp, "{}", serde_json::to_string_pretty(&settings)?)?;
    let new = path.symlink_metadata().is_err();
    tmp.persist(&path)
        .with_context(|| format!("save {}", path.display()))?;
    crate::setup::written(&path, crate::setup::Kind::Personal, new);
    eprintln!("Saved {}", path.display());
    Ok(())
}

pub struct Client {
    #[cfg(feature = "server")]
    pub(crate) local_profile: bool,
    pub(crate) http: reqwest::Client,
    pub(crate) base: Url,
    pub(crate) token_file: PathBuf,
    pub(crate) playback: Playback,
}

impl Client {
    pub fn new(
        server: Option<&str>,
        port: Option<u16>,
        token_file: Option<&Path>,
        playback: Option<Playback>,
    ) -> Result<Self> {
        let server = match server {
            Some(value) => Some(value.to_owned()),
            None => match env::var("KIRIKA_SERVER") {
                Ok(value) => Some(value),
                Err(env::VarError::NotPresent) => None,
                Err(e) => return Err(e).context("invalid KIRIKA_SERVER"),
            },
        };
        let token_file = token_file
            .map(Path::to_owned)
            .or_else(|| env::var_os("KIRIKA_TOKEN_FILE").map(PathBuf::from));
        let playback =
            match (playback, env::var("KIRIKA_PLAYBACK")) {
                (Some(value), _) => Some(value),
                (None, Ok(value)) => Some(Playback::from_str(&value, false).map_err(|_| {
                    anyhow::anyhow!("KIRIKA_PLAYBACK must be server, client or both")
                })?),
                (None, Err(env::VarError::NotPresent)) => None,
                (None, Err(e)) => return Err(e).context("invalid KIRIKA_PLAYBACK"),
            };
        // Fully specified connections work even without a home directory.
        let dir = xdg("XDG_CONFIG_HOME", ".config");
        let saved = match &dir {
            Ok(dir) if server.is_none() || token_file.is_none() || playback.is_none() => {
                Settings::load(&dir.join(SETTINGS_FILE))?
            }
            _ => Settings::default(),
        };
        let address = server.or(saved.server);
        let base = endpoint(
            address.as_deref().unwrap_or(crate::protocol::LOCAL_SERVER),
            port,
        )?;
        let token_file = token_file.or(saved.token_file);
        // An explicit loopback destination may be an SSH tunnel.
        #[cfg(feature = "server")]
        let local_profile = address.is_none() && token_file.is_none();
        let token_file = match token_file {
            Some(path) => path,
            None => token::default_path(&dir?),
        };
        let http = reqwest::Client::builder()
            .redirect(redirect::Policy::none())
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(5))
            .build()?;
        Ok(Self {
            #[cfg(feature = "server")]
            local_profile,
            http,
            base,
            token_file,
            playback: playback.or(saved.playback).unwrap_or_default(),
        })
    }

    pub async fn request(&self, command: RequestKind) -> Result<(StatusCode, Value)> {
        let secret = token::read_file(&self.token_file)?;
        let mut export = match &command {
            RequestKind::Notify {
                output: Some(path), ..
            } => Some(crate::export::Wav::new(path)?),
            _ => None,
        };
        let warm = matches!(command, RequestKind::Warmup);
        let capabilities = matches!(command, RequestKind::VoiceCapabilities(_));
        let wait = matches!(command, RequestKind::Notify { wait: true, .. });
        let playback = if export.is_some() {
            Playback::File
        } else {
            self.playback
        };
        let streaming =
            matches!(command, RequestKind::Notify { .. }) && playback != Playback::Server;
        let request = match command {
            RequestKind::Notify {
                speech, event_id, ..
            } => {
                let mut req = if streaming {
                    // Queued streams may legitimately wait minutes for the first byte.
                    let stream = self
                        .http
                        .post(self.base.join("v1/speak/stream")?)
                        .header(PLAYBACK_HEADER, playback.name())
                        .timeout(Duration::from_secs(3600));
                    if export.is_some() {
                        stream
                    } else {
                        stream.header(ACK_HEADER, "1")
                    }
                } else {
                    self.http.post(self.base.join("v1/speak")?)
                }
                .json(&speech);
                if let Some(key) = event_id {
                    ensure!(
                        valid_event_id(&key),
                        "event ID must contain 1–128 visible ASCII characters without spaces"
                    );
                    req = req.header(IDEMPOTENCY_KEY, key);
                }
                req
            }
            RequestKind::Queue => self.http.get(self.base.join("v1/queue")?),
            RequestKind::Cancel(id) => {
                ensure!(valid_job_id(&id), "invalid job ID");
                self.http
                    .post(self.base.join(&format!("v1/jobs/{id}/cancel"))?)
            }
            RequestKind::Stop => self.http.post(self.base.join("v1/stop")?),
            RequestKind::Mute(seconds) => self
                .http
                .post(self.base.join("v1/mute")?)
                .json(&json!({"seconds":seconds})),
            RequestKind::Unmute => self.http.post(self.base.join("v1/unmute")?),
            RequestKind::Warmup => self.http.post(self.base.join("v1/warmup")?),
            RequestKind::Voices => self.http.get(self.base.join("v1/voices")?),
            RequestKind::VoiceCapabilities(selection) => self
                .http
                .get(self.base.join("v1/voices/capabilities")?)
                .query(&selection),
            RequestKind::Status(None) => self.http.get(self.base.join("ready")?),
            RequestKind::Status(Some(id)) => {
                ensure!(valid_job_id(&id), "invalid job ID");
                self.http.get(self.base.join(&format!("v1/jobs/{id}"))?)
            }
        };
        let response = request
            .bearer_auth(&secret)
            .send()
            .await
            .with_context(|| format!("contact Kirika at {}", self.base))?;
        let status = response.status();
        if capabilities && status == StatusCode::NOT_FOUND {
            return Ok((
                status,
                json!({"error":"capabilities_unavailable","message":"Update the Kirika server to query voice capabilities."}),
            ));
        }
        if streaming {
            if response
                .headers()
                .get(http::header::CONTENT_TYPE)
                .is_some_and(|v| v == PCM_TYPE)
                && matches!(
                    status,
                    StatusCode::OK | StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY
                )
            {
                if let Some(wav) = export.take() {
                    return self.download(response, &secret, wav).await;
                }
                return self.receive(response, &secret).await;
            }
            if status == StatusCode::NOT_FOUND {
                return Ok((
                    status,
                    json!({"error":"stream_unavailable","message":"Check that the Kirika server supports audio streaming."}),
                ));
            }
        }
        let mut body = response.json::<Value>().await?;
        if warm && status.is_success() {
            return timeout(Duration::from_secs(300), self.wait_for_model(&secret))
                .await
                .context("worker warmup timed out")?;
        }
        if export.is_some() && status.is_success() {
            // Idempotency receipts never include audio. Never publish an empty WAV.
            if body["error"].is_null() {
                body["error"] = json!("audio_not_replayed");
            }
        } else if wait && let Some(id) = body["id"].as_str().filter(|id| valid_job_id(id)) {
            let (checked, job) = self.wait_for(&secret, id, body["replayed"] == true).await?;
            return Ok((
                if checked.is_success() {
                    status
                } else {
                    checked
                },
                job,
            ));
        }
        Ok((status, body))
    }

    async fn wait_for_model(&self, secret: &str) -> Result<(StatusCode, Value)> {
        loop {
            let response = self
                .http
                .get(self.base.join("ready")?)
                .bearer_auth(secret)
                .send()
                .await?;
            let status = response.status();
            let body = response.json::<Value>().await?;
            if matches!(body["model"].as_str(), Some("ready" | "simulated")) {
                return Ok((StatusCode::OK, body));
            }
            if status != StatusCode::SERVICE_UNAVAILABLE && !status.is_success() {
                return Ok((status, body));
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }

    async fn download(
        &self,
        mut response: reqwest::Response,
        secret: &str,
        mut wav: crate::export::Wav,
    ) -> Result<(StatusCode, Value)> {
        let id = stream_id(&response).context("missing or invalid WAV job ID")?;
        let status = response.status();
        loop {
            match response.chunk().await {
                Ok(Some(bytes)) => wav.push(&bytes)?,
                Ok(None) => break,
                Err(error) => {
                    // A cancellation can close an in-progress stream before HTTP EOF.
                    if let Ok((code, job)) = self.lookup(secret, &id).await
                        && job["id"] == id
                        && job["state"] == "cancelled"
                    {
                        return Ok((code, job));
                    }
                    return Err(error)
                        .with_context(|| format!("interrupted WAV download for {id}"));
                }
            }
        }
        let (result, job) = self.wait_for(secret, &id, false).await?;
        if result.is_success() && status.is_success() && job["state"] == "streamed" {
            wav.finish()?;
        } else if job["error"].is_null() {
            anyhow::bail!("unconfirmed WAV stream for {id}");
        }
        Ok((if result.is_success() { status } else { result }, job))
    }

    async fn lookup(&self, secret: &str, id: &str) -> Result<(StatusCode, Value)> {
        let response = self
            .http
            .get(self.base.join(&format!("v1/jobs/{id}"))?)
            .bearer_auth(secret)
            .send()
            .await?;
        Ok((response.status(), response.json().await?))
    }

    async fn wait_for(
        &self,
        secret: &str,
        id: &str,
        replayed: bool,
    ) -> Result<(StatusCode, Value)> {
        loop {
            let (status, mut body) = self.lookup(secret, id).await?;
            if !status.is_success() {
                return Ok((status, body));
            }
            ensure!(body["id"] == id, "mismatched job receipt");
            if !matches!(
                body["state"].as_str(),
                Some("queued" | "synthesizing" | "playing")
            ) {
                body["replayed"] = json!(replayed);
                return Ok((status, body));
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }

    async fn receive(
        &self,
        response: reqwest::Response,
        secret: &str,
    ) -> Result<(StatusCode, Value)> {
        let status = response.status();
        let Some(id) = stream_id(&response) else {
            return Ok((
                status,
                json!({"error":"service_error","message":"Missing or invalid stream job ID."}),
            ));
        };
        // Cancellation may arrive after all audio is buffered. Keep watching
        // the job until the local child exits, even after HTTP EOF.
        let cancelled = async {
            loop {
                tokio::time::sleep(Duration::from_millis(400)).await;
                if let Ok((_, job)) = self.lookup(secret, &id).await
                    && matches!(job["state"].as_str(), Some("cancelled" | "expired"))
                {
                    return job;
                }
            }
        };
        let playback = tokio::select! {
            job = cancelled => return Ok((status, job)),
            result = play_stream(response) => result,
        };
        let played = playback.is_ok();
        let mut confirmation = json!({"played":played});
        if let Err(e) = playback {
            eprintln!("Kirika client playback: {e:#}");
            confirmation["diagnostic"] = json!(if e.is::<reqwest::Error>() {
                "stream_interrupted"
            } else {
                "client_playback_failed"
            });
        }
        let ack = self
            .http
            .post(self.base.join(&format!("v1/jobs/{id}/playback"))?)
            .bearer_auth(secret)
            .json(&confirmation)
            .send()
            .await;
        let mut job = match ack {
            Ok(reply) if reply.status().is_success() => reply.json::<Value>().await.ok(),
            _ => self
                .lookup(secret, &id)
                .await
                .ok()
                .map(|(_, job)| job)
                .filter(|job| {
                    matches!(
                        job["state"].as_str(),
                        Some("cancelled" | "expired" | "failed" | "played")
                    )
                }),
        }
        .filter(|job| job["id"] == id)
        .unwrap_or_else(|| {
            json!({
                "id":id, "error":"stream_interrupted",
                "message":"Could not confirm playback. Check speech_status before retrying."
            })
        });
        job["replayed"] = json!(false);
        if !played && !matches!(job["state"].as_str(), Some("cancelled" | "expired")) {
            job["error"] = json!("playback_failed");
            job["message"] = json!(
                "Client playback failed. Check the connection, pw-play and the local PipeWire session."
            );
        }
        Ok((status, job))
    }

    // MCP reserves stdout for JSON-RPC. Only the CLI prints the HTTP response.
    pub async fn print(&self, command: RequestKind) -> Result<()> {
        self.display(command, Format::Compact).await
    }

    pub async fn display(&self, command: RequestKind, format: Format) -> Result<()> {
        let notify = matches!(command, RequestKind::Notify { .. });
        let voices = matches!(command, RequestKind::Voices);
        let queue = matches!(command, RequestKind::Queue);
        let (status, body) = self.request(command).await?;
        let failed = notify && !body["error"].is_null();
        if status.is_success() && voices {
            print_voices(body, format)?;
        } else if format == Format::Plain && status.is_success() && queue {
            print_queue(body)?;
        } else {
            format.print(&body);
        }
        ensure!(status.is_success(), "Kirika HTTP {status}");
        ensure!(!failed, "Kirika speech failed");
        Ok(())
    }
}

pub(crate) fn print_voices(body: Value, format: Format) -> Result<()> {
    if format == Format::Plain {
        let catalog: VoiceCatalog =
            serde_json::from_value(body).context("invalid voice catalog from Kirika")?;
        print!("{catalog}");
    } else {
        format.print(&body);
    }
    Ok(())
}

fn print_queue(mut body: Value) -> Result<()> {
    let pending = body["pending"]
        .as_array()
        .context("invalid queue from Kirika")?;
    let active = body.get("active").filter(|job| !job.is_null());
    let rows: Vec<_> = active
        .into_iter()
        .chain(pending)
        .map(|job| {
            [
                output::cell(&job["id"]),
                output::cell(&job["state"]),
                output::cell(&job["priority"]),
                output::cell(&job["playback"]),
                output::cell(&job["position"]),
                output::cell(&job["estimated_wait_ms"]),
            ]
        })
        .collect();
    if rows.is_empty() {
        println!("Queue is empty.");
    } else {
        print!(
            "{}",
            output::table(
                [
                    "ID",
                    "STATE",
                    "PRIORITY",
                    "PLAYBACK",
                    "POSITION",
                    "WAIT (ms)"
                ],
                rows
            )
        );
    }
    body["active"] = Value::Null;
    body["pending"] = Value::Null;
    println!();
    Format::Plain.print(&body);
    Ok(())
}

#[derive(Deserialize)]
struct VoiceDetail {
    model: String,
    #[serde(default)]
    family: String,
    source: String,
}

#[derive(Deserialize)]
struct VoiceCatalog {
    #[serde(default)]
    details: BTreeMap<String, VoiceDetail>,
    default_voice: String,
    voices: Vec<String>,
    #[serde(default)]
    languages: BTreeMap<String, String>,
    #[serde(default)]
    language_voices: BTreeMap<String, String>,
    #[serde(default)]
    unavailable: BTreeMap<String, String>,
}

impl fmt::Display for VoiceCatalog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "Default voice: {}", self.default_voice.escape_debug())?;
        let mut groups = BTreeMap::new();
        for voice in &self.voices {
            let language = self.languages.get(voice).map_or("", String::as_str);
            let reason = self.unavailable.get(voice).map(String::as_str);
            let heading = self
                .details
                .get(voice)
                .map(|d| (d.family.as_str(), d.model.as_str(), d.source.as_str()));
            groups
                .entry((heading, language, reason))
                .or_insert_with(Vec::new)
                .push(voice.as_str());
        }
        let mut previous = None;
        for ((heading, language, reason), voices) in groups {
            let label = match language {
                "en-us" => "English (US)",
                "en-gb" => "English (UK)",
                "es" => "Spanish",
                "fr-fr" => "French",
                "hi" => "Hindi",
                "it" => "Italian",
                "ja" => "Japanese",
                "pt-br" => "Portuguese (Brazil)",
                "zh" => "Mandarin",
                "" => "Voices",
                other => other,
            };
            if let Some((family, model, source)) = heading {
                if heading != previous || language.is_empty() {
                    writeln!(f)?;
                    if !family.is_empty() {
                        write!(f, "{} · ", output::family_name(family).escape_debug())?;
                    }
                    let source = if source == "builtin" {
                        "built-in"
                    } else {
                        source
                    };
                    write!(f, "{} · {}", model.escape_debug(), source.escape_debug())?;
                }
                if !language.is_empty() {
                    if heading != previous {
                        writeln!(f)?;
                    }
                    write!(f, "{}", label.escape_debug())?;
                }
            } else {
                write!(f, "\n{}", label.escape_debug())?;
            }
            previous = heading;
            if let Some(reason) = reason {
                let detail = match reason {
                    "missing_unidic" => "missing UniDic",
                    "missing_mecab" => "missing MeCab",
                    other => other,
                };
                write!(f, " (unavailable: {})", detail.escape_debug())?;
            } else if let Some(default) = self.language_voices.get(language)
                && default != &self.default_voice
                && voices.contains(&default.as_str())
            {
                write!(f, " (default: {})", default.escape_debug())?;
            }
            writeln!(f, "\n{}", output::names(voices, Some(&self.default_voice)))?;
        }
        write!(f, "\n{}", output::count(self.voices.len(), "voice"))?;
        if !self.details.is_empty() {
            let models: std::collections::BTreeSet<_> =
                self.details.values().map(|d| &d.model).collect();
            write!(f, " · {}", output::count(models.len(), "model"))?;
        }
        if !self.unavailable.is_empty() {
            write!(f, " · {} unavailable", self.unavailable.len())?;
        }
        writeln!(f)
    }
}

fn stream_id(response: &reqwest::Response) -> Option<String> {
    response
        .headers()
        .get(JOB_HEADER)?
        .to_str()
        .ok()
        .filter(|id| valid_job_id(id))
        .map(str::to_owned)
}

// Feed the player directly so the pipe and TCP provide backpressure. Drain the
// response even if pw-play fails, so the server can receive a negative ack.
async fn play_stream(mut response: reqwest::Response) -> Result<()> {
    let first = response.chunk().await?.context("empty audio stream")?;
    let mut player = process::pipewire_child("pw-play")
        .args(PCM_ARGS)
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .context("start pw-play");
    let mut size = 0;
    let mut next = Some(first);
    while let Some(chunk) = next {
        size += chunk.len();
        if let Ok(child) = &mut player {
            let input = child.stdin.as_mut().unwrap();
            if let Err(e) = timeout(DRAIN_TIMEOUT, input.write_all(&chunk))
                .await
                .context("client audio write timed out")
                .and_then(|r| r.context("send PCM to pw-play"))
            {
                player = Err(e);
            }
        }
        next = timeout(Duration::from_secs(300), response.chunk())
            .await
            .context("audio stream stalled")??;
    }
    ensure!(
        size > 0 && size.is_multiple_of(2),
        "incomplete PCM16 stream"
    );
    let mut player = player?;
    drop(player.stdin.take());
    let status = timeout(DRAIN_TIMEOUT, player.wait())
        .await
        .context("client playback timed out")??;
    ensure!(status.success(), "pw-play exited with {status}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_list_groups_presets_and_distinguishes_unavailable_voices() -> Result<()> {
        let catalog: VoiceCatalog = serde_json::from_value(json!({
            "default_voice": "af_heart",
            "voices": ["af_heart", "bf_lily", "am_echo", "jf_alpha", "jm_kumo"],
            "languages": {
                "af_heart": "en-us", "bf_lily": "en-gb", "am_echo": "en-us",
                "jf_alpha": "ja", "jm_kumo": "ja"
            },
            "language_voices": {"en-us": "af_heart", "en-gb": "bf_lily"},
            "unavailable": {"jf_alpha": "missing_unidic", "jm_kumo": "missing_unidic"}
        }))?;
        let listing = catalog.to_string();
        assert!(listing.starts_with("Default voice: af_heart\n"));
        assert!(listing.contains("English (US)\n  af_heart ★  am_echo"));
        assert!(listing.contains("English (UK) (default: bf_lily)"));
        assert!(listing.contains("Japanese (unavailable: missing UniDic)\n  jf_alpha  jm_kumo"));
        assert!(listing.ends_with("5 voices · 2 unavailable\n"));
        Ok(())
    }

    #[test]
    fn voice_list_groups_public_names_by_model_and_source() -> Result<()> {
        let catalog: VoiceCatalog = serde_json::from_value(json!({
            "default_voice":"reader","voices":["vivian","reader","serena"],
            "details":{
                "vivian":{"family":"qwen3-tts","model":"custom","source":"builtin"},
                "serena":{"family":"qwen3-tts","model":"custom","source":"builtin"},
                "reader":{"family":"qwen3-tts","model":"local","source":"trained"}
            }
        }))?;
        let listing = catalog.to_string();
        assert!(listing.contains("Qwen3-TTS · custom · built-in\n  vivian  serena"));
        assert!(listing.contains("Qwen3-TTS · local · trained\n  reader ★"));
        assert!(listing.ends_with("3 voices · 2 models\n"));
        Ok(())
    }

    #[test]
    fn voice_list_handles_plain_names_and_escapes_terminal_controls() -> Result<()> {
        let catalog: VoiceCatalog = serde_json::from_value(json!({
            "default_voice": "test", "voices": ["kirika", "test", "bad\u{1b}[31m"]
        }))?;
        let listing = catalog.to_string();
        assert!(listing.contains("Voices\n  kirika  test"));
        assert!(!listing.contains('\u{1b}'));
        Ok(())
    }

    #[test]
    fn hostnames_use_the_service_port_and_urls_keep_their_scheme() -> Result<()> {
        for (input, port, expected) in [
            ("127.0.0.1", None, "http://127.0.0.1:8765/"),
            ("desktop.local", None, "http://desktop.local:8765/"),
            ("192.168.1.50:9000", None, "http://192.168.1.50:9000/"),
            ("desktop:80", None, "http://desktop/"),
            ("http://desktop/", None, "http://desktop/"),
            ("https://desktop.local", None, "https://desktop.local/"),
            ("https://desktop:8443/", Some(9443), "https://desktop:9443/"),
            ("[::1]", Some(9000), "http://[::1]:9000/"),
        ] {
            assert_eq!(endpoint(input, port)?.as_str(), expected);
        }
        Ok(())
    }

    #[test]
    fn rejects_ambiguous_destinations_and_credentials_in_urls() {
        for input in [
            "",
            "0.0.0.0:8765",
            "[::]",
            "desktop:",
            "desktop:0",
            "desktop:65536",
            "http://",
            "ftp://desktop",
            "desktop/v1/speak",
            "desktop?key=test",
            "desktop#frag",
            "https://me:secret@desktop",
            "http://desktop/../",
            "http://desktop\\other",
            "bad host",
        ] {
            assert!(endpoint(input, None).is_err(), "accepted {input}");
        }
        assert!(endpoint("desktop", Some(0)).is_err());
    }
}
