//! First use of a configured local MCP profile. Only probes are retried,
//! never a tool request that may already have reached the queue.
pub(crate) mod log;

use crate::{
    client::{Client, RequestKind},
    paths, private_dir,
    protocol::{Playback, STARTUP_TIMEOUT},
    setup::demand::{self, Launch},
    token,
};
use anyhow::{Context, Result};
use std::{
    env, fs, io,
    net::Ipv4Addr,
    os::{
        linux::net::SocketAddrExt,
        unix::{
            fs::MetadataExt,
            net::{SocketAddr, UnixListener, UnixStream},
        },
    },
    path::Path,
    process::Stdio,
    time::Duration,
};
use tokio::{
    net::TcpStream,
    process::Command,
    time::{sleep, timeout},
};

const POLL: Duration = Duration::from_millis(100);

pub async fn ensure_running(client: &Client, request: &RequestKind) -> Result<()> {
    let dir = client
        .token_file
        .parent()
        .context("missing profile directory")?;
    if !dir.join("config.toml").is_file() {
        return Ok(());
    }
    let destination = matches!(request, RequestKind::Notify { .. }).then_some(client.playback);
    timeout(STARTUP_TIMEOUT, start(client, dir, destination))
        .await
        .context("Kirika startup timed out. Check kirika status and the service log")?
}

async fn start(client: &Client, dir: &Path, destination: Option<Playback>) -> Result<()> {
    // This is separate from worker.lock, which the server itself needs.
    // Serialize cold starts only until HTTP responds. A missing desktop sink
    // must never block another adapter's queue controls or client playback.
    let lock = fs::File::open(dir)?;
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(fs::TryLockError::WouldBlock) => sleep(POLL).await,
            Err(e) => return Err(e.into()),
        }
    }
    let port = client
        .base
        .port_or_known_default()
        .context("missing port")?;
    // The first live server creates a missing token. Never try to fix a
    // malformed credential by starting another process.
    match client.token_file.symlink_metadata() {
        Ok(_) if token::read_file(&client.token_file).is_err() => return Ok(()),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Ok(()),
        _ => {}
    }
    match TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await {
        Ok(_) => {
            drop(lock);
            if destination.is_none() || !client.token_file.is_file() {
                return Ok(());
            }
            return wait_ready(client, destination, None).await;
        }
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {}
        Err(e) => return Err(e.into()),
    }
    match demand::launch(port).await? {
        Launch::Disabled => Ok(()),
        Launch::Systemd => wait_ready(client, destination, Some(lock)).await,
        Launch::Native { headless } => {
            let mut child = spawn(port, headless)?;
            // Reap the server if it stops while the adapter is still running.
            // Dropping the task handle on readiness leaves it running.
            let exit = tokio::spawn(async move { child.wait().await });
            tokio::select! {
                status = exit => anyhow::bail!(
                    "Kirika exited ({}). Check {}",
                    status??, paths::logs()?.join(log::NAME).display()
                ),
                result = wait_ready(client, destination, Some(lock)) => result,
            }
        }
    }
}

async fn wait_ready(
    client: &Client,
    destination: Option<Playback>,
    mut lock: Option<fs::File>,
) -> Result<()> {
    loop {
        if client.token_file.is_file() {
            match client.request(RequestKind::Status(None)).await {
                Ok((status, body))
                    if matches!(
                        status,
                        http::StatusCode::OK | http::StatusCode::SERVICE_UNAVAILABLE
                    ) && body["ready"].is_boolean() =>
                {
                    drop(lock.take());
                    // Let a headless server explain an impossible playback route immediately.
                    if destination.is_none_or(|route| {
                        route.available(&body, status.is_success())
                            || (matches!(route, Playback::Server | Playback::Both)
                                && body["audio"] == "disabled")
                    }) {
                        break;
                    }
                }
                Err(e)
                    if e.downcast_ref::<reqwest::Error>()
                        .is_some_and(|e| e.is_connect() || e.is_timeout()) => {}
                Ok((status, _)) => anyhow::bail!(
                    "Unexpected Kirika readiness response ({status}). Check the port and token."
                ),
                Err(e) => return Err(e).context("check Kirika readiness"),
            }
        }
        sleep(POLL).await;
    }
    Ok(())
}

fn spawn(port: u16, headless: bool) -> Result<tokio::process::Child> {
    let logs = paths::logs()?;
    private_dir(&logs)?;
    let log = log::open(&logs)?;

    // Unlike the worker, the shared server must outlive the adapter and
    // must not hold any of its JSON-RPC pipes open.
    let mut cmd = Command::new(env::current_exe()?);
    cmd.args(["serve", "--on-demand", "--port", &port.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);
    if let Some(home) = paths::home() {
        cmd.arg("--home").arg(home);
    }
    if headless {
        cmd.arg("--headless");
    }
    // SAFETY: setsid is async-signal-safe and uses no Rust state.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.spawn().context("launch local Kirika service")
}

// A Linux abstract socket leaves no stale PID or socket file. Only a
// same-user local process can request shutdown, even if HTTP is forwarded.
fn control(dir: &Path) -> Result<SocketAddr> {
    let m = dir.metadata()?;
    let name = format!(
        "kirika-{}-{}-{}",
        rustix::process::geteuid().as_raw(),
        m.dev(),
        m.ino()
    );
    Ok(SocketAddr::from_abstract_name(name)?)
}

pub fn listen(dir: &Path) -> Result<tokio::net::UnixListener> {
    let socket = UnixListener::bind_addr(&control(dir)?)?;
    socket.set_nonblocking(true)?;
    Ok(tokio::net::UnixListener::from_std(socket)?)
}

pub async fn wait_for_shutdown(
    socket: Option<tokio::net::UnixListener>,
) -> io::Result<tokio::net::UnixStream> {
    let Some(socket) = socket else {
        return std::future::pending().await;
    };
    loop {
        let (peer, _) = socket.accept().await?;
        if peer.peer_cred()?.uid() == rustix::process::geteuid().as_raw() {
            return Ok(peer);
        }
    }
}

pub async fn shutdown() -> Result<()> {
    let dir = paths::xdg("XDG_CONFIG_HOME", ".config")?;
    let connection = UnixStream::connect_addr(&control(&dir)?)
        .context("no on-demand service for this profile")?;
    connection.set_nonblocking(true)?;
    let connection = tokio::net::UnixStream::from_std(connection)?;
    timeout(Duration::from_secs(20), connection.readable())
        .await
        .context("timed out waiting for Kirika to stop")??;
    Ok(())
}
