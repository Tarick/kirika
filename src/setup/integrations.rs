use super::*;
use clap::CommandFactory;
use clap_complete::Shell;

pub(super) fn completion_paths() -> Result<[(Shell, PathBuf); 2]> {
    let data = paths::standard("XDG_DATA_HOME", ".local/share")?;
    Ok([
        (Shell::Bash, data.join("bash-completion/completions/kirika")),
        (Shell::Zsh, data.join("zsh/site-functions/_kirika")),
    ])
}

pub fn completions(m: &mut Manifest) -> Result<()> {
    if m.portable {
        return Ok(());
    }
    for (shell, path) in completion_paths()? {
        let mut script = Vec::new();
        clap_complete::generate(shell, &mut Cli::command(), "kirika", &mut script);
        let missing = absent(&path)?;
        if !missing {
            let Some(entry) = m.files.get(&path).filter(|e| e.kind == Kind::Completion) else {
                eprintln!("Keeping existing {}", path.display());
                continue;
            };
            if entry.check(&path).is_err() {
                eprintln!("Keeping modified {}", path.display());
                continue;
            }
            if entry.digest == manifest::digest(&script[..])? {
                continue;
            }
        }
        let parent = path.parent().unwrap();
        m.mkdir(parent)?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        tmp.write_all(&script)?;
        if missing {
            tmp.persist_noclobber(&path)?;
        } else {
            tmp.persist(&path)?;
        }
        m.record(&path, Kind::Completion)?;
        m.save()?;
    }
    Ok(())
}

pub fn shortcut(m: &mut Manifest) -> Result<()> {
    if m.portable || m.paths.home.is_none() {
        return Ok(());
    }
    let link = paths::shortcut()?;
    if !absent(&link)? {
        if m.files.contains_key(&link) {
            m.may_replace(&link, Kind::Shortcut)?;
        } else if link != m.paths.executable {
            eprintln!(
                "Keeping existing {}, use the installed binary by absolute path",
                link.display()
            );
        }
        return Ok(());
    }
    m.mkdir(link.parent().unwrap())?;
    std::os::unix::fs::symlink(&m.paths.executable, &link)?;
    m.record(&link, Kind::Shortcut)?;
    m.save()
}

fn service(m: &mut Manifest) -> Result<()> {
    let path = manifest::unit()?;
    m.mkdir(path.parent().unwrap())?;
    m.may_replace(&path, Kind::Service)?;
    let exe = m
        .paths
        .executable
        .to_str()
        .context("invalid installation path")?;
    ensure!(!exe.chars().any(char::is_control), "invalid unit path");
    let escaped = exe
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$");
    let mut body = include_str!("../../systemd/kirika.service").replace(
        "%h/.local/bin/kirika serve",
        &format!("\"{escaped}\" serve"),
    );
    if m.headless {
        body = body
            .replace("Wants=pipewire.service wireplumber.service\n", "")
            .replace("After=pipewire.service wireplumber.service\n", "")
            .replace("\" serve\n", "\" serve --headless\n");
    }
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    tmp.write_all(body.as_bytes())?;
    if absent(&path)? {
        tmp.persist_noclobber(&path)?;
    } else {
        tmp.persist(&path)?;
    }
    m.record(&path, Kind::Service)?;
    m.save()?;
    checked(Command::new("systemctl").args(["--user", "daemon-reload"]))?;
    verify_unit(&path)?;
    checked(Command::new("systemctl").args(["--user", "enable", "--now", "kirika.service"]))
}

// Missing, ours or conflicting. An unavailable CLI or unrecognised output
// must never count as proof a name is free.
fn registration(tool: &str, exe: &Path) -> Result<Option<bool>> {
    let mut cmd = Command::new(tool);
    cmd.args(["mcp", "get", "kirika"]);
    if tool == "codex" {
        cmd.arg("--json");
    }
    let out = cmd
        .output()
        .with_context(|| format!("check {tool} registration"))?;
    let text = String::from_utf8(out.stdout)?;
    if !out.status.success() {
        let error = format!("{} {text}", String::from_utf8_lossy(&out.stderr)).to_lowercase();
        ensure!(
            error.contains("no mcp server") || error.contains("no server found"),
            "could not verify {tool} registration"
        );
        return Ok(None);
    }
    let name = exe.to_str().context("invalid executable name")?;
    if tool == "codex" {
        let data: serde_json::Value = serde_json::from_str(&text)?;
        let transport = &data["transport"];
        Ok(Some(
            transport["command"] == name && transport["args"] == serde_json::json!(["mcp"]),
        ))
    } else {
        let mut lines = text.lines().map(str::trim);
        Ok(Some(
            lines.clone().any(|s| s == format!("Command: {name}"))
                && lines.clone().any(|s| s == "Args: mcp")
                && lines.any(|s| s.starts_with("Scope: User")),
        ))
    }
}

fn register(m: &mut Manifest, tool: &str) -> Result<()> {
    match registration(tool, &m.paths.executable)? {
        None => {
            let mut cmd = Command::new(tool);
            cmd.args(["mcp", "add"]);
            if tool == "claude" {
                cmd.args(["--scope", "user", "--transport", "stdio"]);
            }
            checked(
                cmd.args(["kirika", "--"])
                    .arg(&m.paths.executable)
                    .arg("mcp"),
            )?;
            m.integrations.insert(tool.into());
            m.save()
        }
        Some(true) => Ok(()),
        Some(false) => {
            bail!("keeping existing {tool} MCP registration, resolve the name conflict first")
        }
    }
}

pub fn set_startup(m: &mut Manifest, o: &Options, restart: &mut Restart) -> Result<()> {
    if !o.login() && o.startup.is_none() {
        return Ok(());
    }
    m.manual_start = o.startup == Some(Startup::Manual);
    if !o.login()
        && let Some((unit, entry)) = m.files.iter().find(|(_, e)| e.kind == Kind::Service)
    {
        disable(m, unit)?;
        if !absent(unit)? {
            entry.remove(unit)?;
        }
        restart.0 = false;
        m.files.retain(|_, e| e.kind != Kind::Service);
        m.save()?;
        return checked(Command::new("systemctl").args(["--user", "daemon-reload"]));
    }
    m.save()
}

pub fn install(m: &mut Manifest, o: &Options) -> Result<()> {
    if o.login() {
        service(m)?;
    }
    if o.codex {
        register(m, "codex")?;
    }
    if o.claude {
        register(m, "claude")?;
    }
    Ok(())
}

pub fn restore(m: &mut Manifest) -> Result<()> {
    if !m.portable && m.files.contains_key(&manifest::unit()?) {
        service(m)?;
    }
    for tool in m.integrations.clone() {
        register(m, &tool)?;
    }
    Ok(())
}

fn disable(m: &Manifest, unit: &Path) -> Result<()> {
    if let Some(e) = m.files.get(unit)
        && !absent(unit)?
    {
        e.check(unit)?;
        verify_unit(unit)?;
        checked(Command::new("systemctl").args(["--user", "disable", "--now", "kirika.service"]))?;
    }
    Ok(())
}

pub fn detach(m: &mut Manifest) -> Result<()> {
    if m.portable {
        return Ok(());
    }
    disable(m, &manifest::unit()?)?;
    for tool in m.integrations.clone() {
        match registration(&tool, &m.paths.executable)? {
            Some(true) => {
                let mut cmd = Command::new(&tool);
                cmd.args(["mcp", "remove"]);
                if tool == "claude" {
                    cmd.args(["--scope", "user"]);
                }
                checked(cmd.arg("kirika"))?;
            }
            Some(false) => eprintln!("Leaving modified {tool} registration in place"),
            None => {}
        }
        m.integrations.remove(&tool);
        m.save()?;
    }
    Ok(())
}

pub(super) const SHOW_UNIT: [&str; 5] = [
    "--user",
    "show",
    "--property=FragmentPath",
    "--value",
    "kirika.service",
];

fn verify_unit(path: &Path) -> Result<()> {
    let out = Command::new("systemctl").args(SHOW_UNIT).output()?;
    check_unit(path, out)
}

pub(super) fn check_unit(path: &Path, out: std::process::Output) -> Result<()> {
    ensure!(
        out.status.success() && Path::new(String::from_utf8(out.stdout)?.trim()) == path,
        "cannot verify loaded kirika.service, refusing to manage another service"
    );
    Ok(())
}

pub fn active() -> Result<bool> {
    Ok(Command::new("systemctl")
        .args(["--user", "is-active", "--quiet", "kirika.service"])
        .status()?
        .success())
}

// Restore a running user service even when a component download fails.
pub struct Restart(bool);
impl Restart {
    pub fn resume(mut self) -> Result<()> {
        if self.0 {
            self.0 = false;
            checked(Command::new("systemctl").args(["--user", "start", "kirika.service"]))?;
        }
        Ok(())
    }
}
impl Drop for Restart {
    fn drop(&mut self) {
        if self.0
            && let Err(e) =
                checked(Command::new("systemctl").args(["--user", "start", "kirika.service"]))
        {
            eprintln!("Could not restart kirika.service: {e:#}");
        }
    }
}

pub fn pause(m: &Manifest) -> Result<Restart> {
    if let Some((unit, e)) = m.files.iter().find(|(_, e)| e.kind == Kind::Service)
        && !absent(unit)?
        && active()?
    {
        e.check(unit)?;
        verify_unit(unit)?;
        checked(Command::new("systemctl").args(["--user", "stop", "kirika.service"]))?;
        return Ok(Restart(true));
    }
    Ok(Restart(false))
}

pub fn ready(m: &Manifest) -> Result<()> {
    eprintln!("Waiting for local speech service");
    let start = std::time::Instant::now();
    while start.elapsed().as_secs() < 90 {
        let out = Command::new(&m.paths.executable)
            .env_remove("KIRIKA_HOME")
            .args(["status", "--server", "127.0.0.1:8765", "--token-file"])
            .arg(m.paths.config.join("token"))
            .output()?;
        if let Ok(status) = serde_json::from_slice::<serde_json::Value>(&out.stdout)
            && status["mode"] == "live"
            && (status["ready"] == true || m.headless && status["destinations"]["client"] == true)
        {
            eprintln!("Kirika is ready");
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    bail!("local service is not ready, inspect journalctl --user -u kirika.service")
}
