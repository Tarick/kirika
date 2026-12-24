//! User-scoped installation. All privileged system packages stay outside Kirika.
pub(crate) mod completions;
#[cfg(feature = "server")]
pub(crate) mod demand;
#[cfg(feature = "server")]
mod desktop;
mod integrations;
mod manifest;
mod migrate;
#[cfg(feature = "server")]
mod selection;

use crate::{
    Action, Cli,
    paths::{self, Paths},
};
use anyhow::{Context, Result, bail, ensure};
use clap::Args;
pub(crate) use manifest::absent;
#[cfg(feature = "server")]
pub(crate) use manifest::install_import;
pub(crate) use manifest::{Kind, reset_client_settings, written};
use manifest::{Manifest, hash};
use std::{
    env, fs,
    io::{self, IsTerminal, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

use crate::model::{HIGGS_FILE, KOKORO_FILE, MULTILINGUAL_FILE, QWEN_FILE};

#[derive(Clone, Copy, PartialEq, clap::ValueEnum)]
enum Startup {
    OnDemand,
    Login,
    Manual,
}

#[derive(Args, Default)]
pub struct Options {
    #[cfg(feature = "server")]
    #[command(flatten)]
    languages: crate::language::LanguageOptions,
    /// Install CLI and MCP only, skipping local inference.
    #[arg(long,conflicts_with_all=["headless","with_import","engine","systemd","model"])]
    #[cfg_attr(feature = "server", arg(conflicts_with_all=["languages","add_language","language_voice"]))]
    client: bool,
    /// Prepare local inference without a desktop audio session.
    #[arg(long)]
    headless: bool,
    /// Disable shortcuts, shell completions and external integrations. Requires a custom home.
    #[arg(long,conflicts_with_all=["systemd","codex","claude"])]
    portable: bool,
    /// Store GGUF downloads here. Existing files remain user-owned.
    #[arg(long, value_name = "DIR")]
    models_dir: Option<PathBuf>,
    /// Choose the speech model. Auto recomputes the hardware recommendation.
    #[cfg(feature = "server")]
    #[arg(long,value_enum,conflicts_with_all=["client","move_home","move_models"])]
    model_family: Option<selection::Choice>,
    /// Existing reference voice for Qwen3 Base or Higgs.
    #[cfg(feature = "server")]
    #[arg(long, value_parser=crate::speech::voice_name, conflicts_with_all=["client","move_home","move_models"])]
    voice: Option<String>,
    /// Use an existing GGUF file in place.
    #[arg(long)]
    model: Option<PathBuf>,
    /// Use a local audio.cpp worker instead of downloading workers.
    #[arg(long)]
    engine: Option<PathBuf>,
    /// Download offline voice import tools (requires FFmpeg).
    #[arg(long)]
    with_import: bool,
    /// Local service startup. New installations default to on-demand for MCP.
    #[arg(long, value_enum, conflicts_with_all=["client", "systemd", "move_home", "move_models"])]
    startup: Option<Startup>,
    /// Enable the user service at login (same as --startup login).
    #[arg(long)]
    systemd: bool,
    /// Register the MCP adapter and install the kirika-mcp skill for Codex.
    #[arg(long)]
    codex: bool,
    /// Register the MCP adapter and install the kirika-mcp skill for Claude Code at user scope.
    #[arg(long)]
    claude: bool,
    /// Use defaults without prompts, including consent to download model weights.
    #[arg(long, short)]
    yes: bool,
    /// Relocate managed weights and update the saved model path.
    #[arg(long,conflicts_with_all=["move_home","model","models_dir"])]
    move_models: Option<PathBuf>,
    /// Relocate a managed installation to a new directory.
    #[arg(long,conflicts_with_all=["models_dir","model"])]
    move_home: Option<PathBuf>,
}

impl Options {
    fn login(&self) -> bool {
        self.systemd || self.startup == Some(Startup::Login)
    }
}

#[derive(Args)]
pub struct Removal {
    /// Show the complete plan without modifying files or stopping services.
    #[arg(long)]
    dry_run: bool,
    /// Also remove weights downloaded into private model storage.
    #[arg(long)]
    remove_models: bool,
    /// Also remove managed models, personal settings, credentials and voices.
    #[arg(long)]
    purge: bool,
    /// Additional explicit consent to delete voice references with --purge.
    #[arg(long, requires = "purge")]
    confirm_voices: bool,
    /// Skip the final confirmation (voice deletion still requires consent).
    #[arg(long, short)]
    yes: bool,
}

fn prompt(label: &str) -> Result<String> {
    eprint!("{label} ");
    io::stderr().flush()?;
    let mut line = String::new();
    ensure!(io::stdin().read_line(&mut line)? > 0, "no input, cancelled");
    Ok(line.trim().into())
}

fn confirm(question: &str) -> Result<bool> {
    Ok(matches!(
        prompt(&format!("{question} [y/N]"))?
            .to_lowercase()
            .as_str(),
        "y" | "yes"
    ))
}

pub fn wizard(cli: &mut Cli) -> Result<()> {
    let Action::Setup(ref mut o) = cli.command else {
        return Ok(());
    };
    if o.yes || o.move_models.is_some() || o.move_home.is_some() {
        return Ok(());
    }
    ensure!(
        io::stdin().is_terminal(),
        "use --yes for noninteractive setup"
    );
    eprintln!("Kirika • Linux setup");
    #[cfg(feature = "server")]
    if !o.languages.add_language.is_empty() {
        return Ok(());
    }
    if cfg!(feature = "server") && !o.client && !o.headless {
        match prompt("Install [d]esktop, [c]lient or [h]eadless server? [d]")?.as_str() {
            "c" | "client" => o.client = true,
            "h" | "headless" => o.headless = true,
            "d" | "desktop" | "" => {}
            _ => bail!("unknown installation type"),
        }
    }
    if cli.home.is_none() && env::var_os("KIRIKA_HOME").is_none() {
        let root =
            prompt("Application directory (Enter keeps the current layout or XDG defaults)")?;
        if !root.is_empty() {
            cli.home = Some(root.into());
        }
    }
    if cli.home.is_some() && !o.portable && !o.login() && !o.codex && !o.claude {
        o.portable = confirm("Portable installation without shortcuts or integrations?")?;
    }
    if cfg!(feature = "server") && !o.client {
        if o.model.is_none() && o.models_dir.is_none() && env::var_os("KIRIKA_MODEL").is_none() {
            let choice = prompt("Models directory or existing GGUF file (Enter keeps default)")?;
            if !choice.is_empty() {
                let p = PathBuf::from(choice);
                if p.is_file() {
                    o.model = Some(p)
                } else {
                    o.models_dir = Some(p)
                }
            }
        }
        o.with_import = o.with_import || confirm("Include offline voice import tools?")?;
        if !o.systemd && o.startup.is_none() {
            let choices = if o.portable {
                "[o]n demand from MCP or [m]anually"
            } else {
                "[o]n demand from MCP, at [l]ogin (systemd) or [m]anually"
            };
            o.startup = match prompt(&format!(
                "Start HTTP {choices}? [Enter keeps current, default on demand]"
            ))?
            .as_str()
            {
                "" => None,
                "o" | "on-demand" => Some(Startup::OnDemand),
                "l" | "login" if !o.portable => Some(Startup::Login),
                "m" | "manual" => Some(Startup::Manual),
                _ => bail!("unknown startup mode"),
            };
        }
    }
    if (o.client || !cfg!(feature = "server")) && cli.server.is_none() {
        let server = prompt("Server host:port or URL (Enter to configure later)")?;
        if !server.is_empty() {
            cli.server = Some(server);
            if cli.token_file.is_none() {
                let path = prompt("Path to private desktop token (Enter for default)")?;
                if !path.is_empty() {
                    cli.token_file = Some(path.into());
                }
            }
        }
    }
    if !o.portable {
        o.codex = o.codex || confirm("Register MCP and install the kirika-mcp skill for Codex?")?;
        o.claude =
            o.claude || confirm("Register MCP and install the kirika-mcp skill for Claude Code?")?;
    }
    Ok(())
}

fn variable(key: &str) -> Option<PathBuf> {
    env::var_os(key).map(PathBuf::from)
}

pub fn show(json: bool) -> Result<()> {
    let p = Paths::current()?;
    let saved = if absent(&p.manifest())? {
        None
    } else {
        Some(Manifest::load(&p)?)
    };
    let models = variable("KIRIKA_MODELS_DIR")
        .or_else(|| saved.as_ref().map(|m| m.models_dir.clone()))
        .unwrap_or_else(|| p.data.join("models"));
    let mut info = serde_json::json!({
        "executable":p.executable,"config":p.config,"models":models,
        "engines":p.data.join("engines"),"voices":p.data.join("voices"),"import":p.data.join("import"),
        "cache":p.cache,"logs":p.logs,"state":p.state,"manifest":p.manifest()
    });
    if let Some(family) = saved.as_ref().and_then(|m| m.model_family) {
        info["model_family"] = serde_json::json!(family);
    }
    let model = saved.and_then(|m| m.model);
    #[cfg(feature = "server")]
    let model = fs::read_to_string(p.config.join("config.toml"))
        .ok()
        .and_then(|t| toml::from_str::<crate::Config>(&t).ok())
        .map(|c| {
            info["model_family"] = serde_json::json!(c.model_family);
            info["languages"] = serde_json::json!(c.languages);
            info["backend"] = serde_json::json!(c.backend);
            c.model
        })
        .or(model);
    let mut model = model;
    if variable("KIRIKA_MODELS_DIR").is_some()
        && let Some(name) = model.as_ref().and_then(|m| m.file_name())
    {
        model = Some(models.join(name));
    }
    if let Some(file) = variable("KIRIKA_MODEL").or(model) {
        info["model"] = serde_json::json!(file)
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&info)?);
    } else {
        for (name, value) in info.as_object().unwrap() {
            println!("{name:14} {}", value.as_str().unwrap_or_default());
        }
    }
    Ok(())
}

fn checked(cmd: &mut Command) -> Result<()> {
    let status = cmd
        .status()
        .with_context(|| format!("run {:?}", cmd.get_program()))?;
    ensure!(
        status.success(),
        "{:?} failed ({status})",
        cmd.get_program()
    );
    Ok(())
}

fn install_binary(m: &mut Manifest, source: &Path) -> Result<()> {
    let dest = m.paths.executable.clone();
    m.mkdir(dest.parent().unwrap())?;
    m.may_replace(&dest, Kind::Binary)?;
    if m.paths.home.is_some() {
        m.may_replace(&m.paths.data.join("bin/.kirika-home"), Kind::Marker)?;
    }
    if source != dest {
        let mut file = tempfile::NamedTempFile::new_in(dest.parent().unwrap())?;
        io::copy(&mut fs::File::open(source)?, &mut file)?;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o755))?;
        file.as_file().sync_all()?;
        if absent(&dest)? {
            file.persist_noclobber(&dest)?;
        } else {
            file.persist(&dest)?;
        }
    }
    m.record(&dest, Kind::Binary)?;
    m.marker()?;
    m.version = env!("CARGO_PKG_VERSION").into();
    m.save()
}

fn preflight(p: &Paths) -> Result<()> {
    ensure!(
        !rustix::process::geteuid().is_root(),
        "run as your desktop user, without sudo"
    );
    for path in [
        &p.data,
        &p.state,
        &p.config,
        &p.cache,
        &p.logs,
        &p.executable,
    ] {
        paths::absolute(path)?;
    }
    Ok(())
}

pub async fn run(cli: Cli) -> Result<()> {
    let Action::Setup(ref o) = cli.command else {
        unreachable!()
    };
    let p = Paths::current()?;
    preflight(&p)?;
    if o.move_home.is_some() || o.move_models.is_some() {
        #[cfg(feature = "server")]
        ensure!(
            o.languages.languages.is_empty()
                && o.languages.add_language.is_empty()
                && o.languages.language_voice.is_empty(),
            "Change languages separately from moving the installation"
        );
        return migrate::relocate(&p, o);
    }
    ensure!(
        cli.port.is_none(),
        "include the port in --server HOST:PORT for a client, or use serve --port PORT"
    );
    let client = o.client || !cfg!(feature = "server");
    #[cfg(feature = "server")]
    ensure!(
        !client
            || (cli.backend.is_none()
                && cli.device.is_none()
                && o.model_family.is_none()
                && o.languages.languages.is_empty()
                && o.languages.add_language.is_empty()
                && o.languages.language_voice.is_empty()),
        "inference options require local inference"
    );
    ensure!(
        !client
            || !(o.systemd
                || o.startup.is_some()
                || o.headless
                || o.with_import
                || o.model.is_some()
                || o.engine.is_some()),
        "local speech options require a desktop build and installation"
    );
    ensure!(
        !o.portable || p.home.is_some(),
        "--portable requires --home or KIRIKA_HOME"
    );
    if !client {
        ensure!(
            cli.server.is_none() && cli.token_file.is_none() && cli.playback.is_none(),
            "remote connection options require --client"
        );
    }
    let mut initial = Manifest::fresh(p.clone())?;
    if !absent(&p.manifest())? {
        initial = Manifest::load(&p)?;
    }
    initial.portable |= o.portable;
    ensure!(
        !initial.portable || !(o.login() || o.codex || o.claude),
        "portable installs do not register external integrations"
    );
    if let Some(dir) = o
        .models_dir
        .clone()
        .or_else(|| variable("KIRIKA_MODELS_DIR"))
    {
        let dir = paths::absolute(&dir)?;
        ensure!(
            initial.models_dir == dir || !initial.files.values().any(|e| e.kind == Kind::Model),
            "use setup --move-models to relocate installed weights"
        );
        initial.models_dir = dir;
    }
    eprintln!("Executable  {}", p.executable.display());
    if !initial.portable {
        eprintln!("Install Bash and Zsh completions");
    }
    #[cfg(feature = "server")]
    let plan = if client {
        None
    } else {
        eprintln!("Models      {}", initial.models_dir.display());
        Some(selection::choose(&initial, &cli, o).await?)
    };
    if o.login() {
        eprintln!("Enable systemd login service");
    } else if o.startup.is_some() && initial.files.values().any(|e| e.kind == Kind::Service) {
        eprintln!("Disable and remove the managed systemd login service");
    }
    if o.codex || o.claude {
        eprintln!("Register selected MCP integrations");
    }
    for path in integrations::selected_skills(&initial, o)? {
        eprintln!("Install or update skill {}", path.display());
    }
    ensure!(o.yes || confirm("Proceed with installation?")?, "cancelled");
    initial.mkdir(&p.state)?;
    let guard = Manifest::lock(&p)?;
    if !absent(&p.manifest())? {
        let old = Manifest::load(&p)?;
        ensure!(
            old.checksum_matches(&initial),
            "installation changed during setup, retry"
        );
        ensure!(
            !o.portable || old.portable,
            "use a fresh directory for a portable installation"
        );
        ensure!(
            old.client == client,
            "use a separate home for a different installation type"
        );
    }
    if !initial.client && !client {
        for (path, entry) in &initial.files {
            if entry.kind == Kind::Personal && !absent(path)? {
                entry.check(path)?;
            }
        }
    }
    let (mut restart, idle) = pause_and_lock(&initial)?;
    let mut m = initial;
    m.client = client;
    m.headless = o.headless || m.headless;
    m.with_import |= o.with_import;
    let config = m.paths.config.clone();
    m.mkdir(&config)?;
    install_binary(&mut m, &env::current_exe()?)?;
    integrations::shortcut(&mut m)?;
    completions::install(&mut m)?;
    drop(idle);
    drop(guard);
    provision(
        &p,
        &cli,
        #[cfg(feature = "server")]
        plan,
    )
    .await?;
    let _guard = Manifest::lock(&p)?;
    let mut m = Manifest::load(&p)?;
    integrations::set_startup(&mut m, o, &mut restart)?;
    integrations::install(&mut m, o)?;
    drop(_guard);
    restart.resume()?;
    let has_unit = m.files.values().any(|e| e.kind == Kind::Service);
    if o.login() || has_unit && integrations::active()? {
        integrations::ready(&m)?;
    }
    eprintln!("Installed {}", p.executable.display());
    if client && cli.server.is_none() {
        eprintln!("Connect with kirika config --server HOST:PORT --token-file PATH");
    } else if client {
        eprintln!("Check the remote connection with kirika doctor --remote-only");
    } else if !has_unit {
        if !m.manual_start {
            eprintln!("MCP starts HTTP on first use and unloads the model after 15 minutes idle.");
        }
        eprintln!(
            "For foreground use run {:?} serve{}",
            p.executable,
            if m.headless { " --headless" } else { "" }
        );
    }
    Ok(())
}

async fn provision(
    p: &Paths,
    cli: &Cli,
    #[cfg(feature = "server")] plan: Option<selection::Plan>,
) -> Result<()> {
    let _guard = Manifest::lock(p)?;
    let m = Manifest::load(p)?;
    if m.client {
        drop(_guard);
        if cli.server.is_some() || cli.token_file.is_some() || cli.playback.is_some() {
            crate::client::configure(
                cli.server.clone(),
                cli.token_file.clone(),
                cli.playback,
                false,
            )?;
        }
        return Ok(());
    }
    #[cfg(feature = "server")]
    {
        let mut m = m;
        let plan = match plan {
            Some(p) => p,
            None => {
                let Action::Setup(o) = &cli.command else {
                    unreachable!()
                };
                selection::choose(&m, cli, o).await?
            }
        };
        let cfg = desktop::prepare(&mut m, plan).await?;
        drop(_guard);
        desktop::initialize(&m, &cfg)?;
        let _guard = Manifest::lock(p)?;
        let mut m = Manifest::load(p)?;
        m.model = Some(cfg.model);
        m.model_family = Some(cfg.model_family);
        m.save()?;
        Ok(())
    }
    #[cfg(not(feature = "server"))]
    bail!("desktop installation requires the full binary")
}

pub async fn repair() -> Result<()> {
    let p = Paths::current()?;
    preflight(&p)?;
    let guard = Manifest::lock(&p)?;
    let mut m = Manifest::load(&p)?;
    for (path, e) in &m.files {
        if !absent(path)? {
            e.maintenance_snapshot(path)?;
        } else {
            eprintln!("Missing {}", path.display());
        }
    }
    let restart = integrations::pause(&m)?;
    if absent(&p.executable)? {
        install_binary(&mut m, &env::current_exe()?)?;
    }
    m.marker()?;
    m.save()?;
    integrations::shortcut(&mut m)?;
    completions::install(&mut m)?;
    drop(guard);
    let cli = <Cli as clap::Parser>::parse_from(["kirika", "setup", "--yes"]);
    provision(
        &p,
        &cli,
        #[cfg(feature = "server")]
        None,
    )
    .await?;
    let _guard = Manifest::lock(&p)?;
    let mut m = Manifest::load(&p)?;
    integrations::restore(&mut m)?;
    for (path, e) in &m.files {
        e.maintenance_snapshot(path)
            .with_context(|| format!("restore {} from backup", path.display()))?;
    }
    restart.resume()?;
    eprintln!("Installation verified");
    Ok(())
}

pub fn update() -> Result<()> {
    let p = Paths::current()?;
    preflight(&p)?;
    let m = Manifest::load(&p)?;
    let mut cmd = Command::new("bash");
    cmd.arg("-c")
        .arg(include_str!("../../install.sh"))
        .arg("install.sh")
        .arg("--yes");
    if m.client {
        cmd.arg("--client");
    }
    if m.headless {
        cmd.arg("--headless");
    }
    if let Some(root) = p.home {
        cmd.arg("--home").arg(root);
    }
    checked(&mut cmd)
}

pub fn remove(opts: Removal) -> Result<()> {
    let p = Paths::current()?;
    preflight(&p)?;
    let _guard = Manifest::lock(&p).context("no accessible installation state")?;
    let mut m = Manifest::load(&p)?;
    let mut remove = Vec::new();
    let mut voices = false;
    let mut changed = false;
    for (path, e) in &m.files {
        if e.kind == Kind::Model && m.shared_model() {
            println!("Keep    {} (shared storage)", path.display());
            continue;
        }
        let selected = match e.kind {
            Kind::Personal | Kind::Voice | Kind::Log => opts.purge,
            Kind::Model => opts.purge || opts.remove_models,
            _ => true,
        };
        if !selected {
            println!("Keep    {}", path.display());
            continue;
        }
        if !absent(path)? && e.check(path).is_err() {
            println!("Keep    {} (changed or unsafe)", path.display());
            changed = true;
            continue;
        }
        voices |= e.kind == Kind::Voice;
        println!("Remove  {}", path.display());
        remove.push(path.clone());
    }
    if let Some(path) = &m.model
        && !m.files.contains_key(path)
    {
        println!("Keep    {} (external)", path.display());
    }
    for name in &m.integrations {
        println!("Check   {name} registration before removal");
    }
    if opts.dry_run {
        return Ok(());
    }
    ensure!(
        opts.yes || confirm("Remove listed components?")?,
        "cancelled"
    );
    if voices && !opts.confirm_voices {
        ensure!(
            !opts.yes && confirm("Permanently delete voice recordings and transcripts?")?,
            "voice removal requires --confirm-voices"
        );
    }
    let had_service = m.files.values().any(|e| e.kind == Kind::Service);
    let (mut restart, _worker) = pause_and_lock(&m)?;
    integrations::detach(&mut m)?;
    restart.cancel();
    // Keep the uninstaller available until all other operations succeed.
    remove.sort_by_key(|path| matches!(m.files[path].kind, Kind::Binary | Kind::Shortcut));
    for path in remove {
        if !absent(&path)? {
            m.files[&path].remove(&path)?;
        }
        m.files.remove(&path);
    }
    if had_service {
        checked(Command::new("systemctl").args(["--user", "daemon-reload"]))?;
    }
    if opts.purge && m.shared_model() {
        m.files.retain(|_, e| e.kind != Kind::Model);
    }
    m.cleanup()?;
    ensure!(
        !changed,
        "some files changed, retained their records for review"
    );
    Ok(())
}

// Only a verified, managed unit may be stopped. On lock failure the restart
// guard restores it before any registration or installed file is changed.
fn pause_and_lock(m: &Manifest) -> Result<(integrations::Restart, Option<fs::File>)> {
    let restart = integrations::pause(m)?;
    let worker = worker_lock(&m.paths)?;
    Ok((restart, worker))
}

fn worker_lock(p: &Paths) -> Result<Option<fs::File>> {
    let path = p.config.join("worker.lock");
    if absent(&path)? {
        return Ok(None);
    }
    use std::os::unix::fs::OpenOptionsExt;
    let file = fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    ensure!(file.metadata()?.is_file(), "invalid worker lock");
    file.try_lock().context(
        "stop the active Kirika worker and retry (use kirika shutdown for an on-demand service)",
    )?;
    Ok(Some(file))
}
