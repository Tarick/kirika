//! User-scoped installation. All privileged system packages stay outside Kirika.
pub(crate) mod completions;
#[cfg(feature = "server")]
mod configure;
#[cfg(feature = "server")]
pub(crate) use configure::{default_voice, write_config};
#[cfg(feature = "server")]
pub(crate) mod demand;
#[cfg(feature = "server")]
mod desktop;
#[cfg(feature = "server")]
pub(crate) use desktop::{download_model, ensure_worker_family};
mod integrations;
mod manifest;
mod migrate;
#[cfg(feature = "server")]
mod selection;
#[cfg(feature = "server")]
pub(crate) use selection::Choice;
#[cfg(feature = "server")]
mod voice;
#[cfg(feature = "server")]
pub(crate) use voice::delete_voice;

use crate::{
    cli::setup::{Common, Options, Role},
    client,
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

#[cfg(feature = "server")]
pub(crate) fn package_path(id: &str) -> Result<PathBuf> {
    let root = if let Some(dir) = variable("KIRIKA_MODELS_DIR") {
        paths::absolute(&dir)?
    } else if !absent(&paths::xdg("XDG_STATE_HOME", ".local/state")?.join("installation.json"))? {
        Manifest::load(&Paths::current()?)?.models_dir
    } else {
        paths::xdg("XDG_DATA_HOME", ".local/share")?.join("models")
    };
    Ok(root.join(&crate::catalog::builtin(id).filename))
}

#[derive(Clone, Copy, PartialEq, clap::ValueEnum)]
pub(crate) enum Startup {
    OnDemand,
    Login,
    Manual,
}

impl Options {
    fn login(&self) -> bool {
        self.local.systemd || self.local.startup == Some(Startup::Login)
    }

    #[cfg(feature = "server")]
    fn local_requested(&self) -> bool {
        matches!(self.role, Role::Desktop | Role::Headless) || self.local != Default::default()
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

pub fn choose_home(o: &Options, home: &mut Option<PathBuf>) -> Result<()> {
    #[cfg(feature = "server")]
    if o.manual.configure_only {
        return Ok(());
    }
    if o.common.yes || o.move_models.is_some() || o.move_home.is_some() {
        return Ok(());
    }
    ensure!(
        io::stdin().is_terminal(),
        "use --yes for noninteractive setup"
    );
    eprintln!("Kirika • Linux setup");
    #[cfg(feature = "server")]
    if !o.local.languages.add_language.is_empty() {
        return Ok(());
    }
    if home.is_none() {
        let p = Paths::at(None)?;
        if absent(&p.manifest())?
            && absent(&p.config.join("config.toml"))?
            && absent(&p.config.join(crate::client::SETTINGS_FILE))?
        {
            let root = prompt("Application directory (Enter for XDG defaults)")?;
            if !root.is_empty() {
                *home = Some(root.into());
            }
        }
    }
    Ok(())
}

fn wizard(o: &mut Options, m: &Manifest, installed: bool) -> Result<()> {
    if o.common.yes {
        return Ok(());
    }
    #[cfg(feature = "server")]
    if !o.local.languages.add_language.is_empty() {
        return Ok(());
    }
    #[cfg(feature = "server")]
    let configured = !absent(&m.paths.config.join("config.toml"))?;
    #[cfg(feature = "server")]
    if !installed && !configured && o.role == Role::Auto && !o.local_requested() {
        match prompt("Install [d]esktop, [c]lient or [h]eadless server? [d]")?.as_str() {
            "c" | "client" => o.role = Role::Client,
            "h" | "headless" => o.role = Role::Headless,
            "d" | "desktop" | "" => {}
            _ => bail!("unknown installation type"),
        }
    }
    if !installed
        && m.paths.home.is_some()
        && !o.common.portable
        && !o.login()
        && !o.common.codex
        && !o.common.claude
    {
        o.common.portable = confirm("Portable installation without shortcuts or integrations?")?;
    }
    #[cfg(feature = "server")]
    if !installed && o.role != Role::Client {
        if !configured
            && o.local.model.is_none()
            && o.common.models_dir.is_none()
            && env::var_os("KIRIKA_MODEL").is_none()
            && env::var_os("KIRIKA_MODELS_DIR").is_none()
        {
            let choice = prompt("Models directory or existing GGUF file (Enter keeps default)")?;
            if !choice.is_empty() {
                let p = PathBuf::from(choice);
                if p.is_file() {
                    o.local.model = Some(p)
                } else {
                    o.common.models_dir = Some(p)
                }
            }
        }
        o.local.with_import =
            o.local.with_import || confirm("Include offline voice import tools?")?;
        if !o.local.systemd && o.local.startup.is_none() {
            let choices = if o.common.portable {
                "[o]n demand from MCP or [m]anually"
            } else {
                "[o]n demand from MCP, at [l]ogin (systemd) or [m]anually"
            };
            o.local.startup = match prompt(&format!(
                "Start HTTP {choices}? [Enter keeps current, default on demand]"
            ))?
            .as_str()
            {
                "" => None,
                "o" | "on-demand" => Some(Startup::OnDemand),
                "l" | "login" if !o.common.portable => Some(Startup::Login),
                "m" | "manual" => Some(Startup::Manual),
                _ => bail!("unknown startup mode"),
            };
        }
    }
    if o.role == Role::Client
        && o.settings.server.is_none()
        && let client::Settings {
            server: None,
            token_file,
            ..
        } = client::Settings::load(&m.paths.config.join(client::SETTINGS_FILE))?
    {
        let server = prompt("Server host:port or URL (Enter to configure later)")?;
        if !server.is_empty() {
            o.settings.server = Some(server);
            if o.settings.token_file.is_none() && token_file.is_none() {
                let path = prompt("Path to private desktop token (Enter for default)")?;
                if !path.is_empty() {
                    o.settings.token_file = Some(path.into());
                }
            }
        }
    }
    if !installed && !o.common.portable {
        o.common.codex =
            o.common.codex || confirm("Register MCP and install the kirika-mcp skill for Codex?")?;
        o.common.claude = o.common.claude
            || confirm("Register MCP and install the kirika-mcp skill for Claude Code?")?;
    }
    Ok(())
}

fn variable(key: &str) -> Option<PathBuf> {
    env::var_os(key).map(PathBuf::from)
}

pub fn show(format: crate::cli::Format) -> Result<()> {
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
    format.print(&info);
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

pub async fn run(mut options: Options) -> Result<()> {
    #[cfg(feature = "server")]
    if options.manual.configure_only {
        return configure::manual(&options).await;
    }
    let p = Paths::current()?;
    preflight(&p)?;
    if options.move_home.is_some() || options.move_models.is_some() {
        return migrate::relocate(&p, &options);
    }
    let installed = !absent(&p.manifest())?;
    let mut initial = if installed {
        Manifest::load(&p)?
    } else {
        Manifest::fresh(p.clone())?
    };
    if options.role == Role::Auto {
        if initial.client || !cfg!(feature = "server") {
            options.role = Role::Client;
        } else if initial.headless {
            options.role = Role::Headless;
        }
        // A client profile can predate the installer.
        #[cfg(feature = "server")]
        if !installed
            && !options.local_requested()
            && absent(&p.config.join("config.toml"))?
            && (!options.settings.is_empty()
                || client::Settings::load(&p.config.join(client::SETTINGS_FILE))?
                    .server
                    .is_some())
        {
            options.role = Role::Client;
        }
    }
    options.common.portable |= initial.portable;
    options.local.with_import |= initial.with_import;
    wizard(&mut options, &initial, installed)?;
    let o = &options;
    let client = o.role == Role::Client;
    ensure!(
        !installed || client == initial.client,
        "use a separate home for a different installation type"
    );
    #[cfg(feature = "server")]
    ensure!(
        !client || !o.local_requested(),
        "local speech options require a desktop or headless installation"
    );
    ensure!(
        !o.common.portable || p.home.is_some(),
        "--portable requires --home or KIRIKA_HOME"
    );
    ensure!(
        client || o.settings.is_empty(),
        "use kirika setup client for remote connection options"
    );
    initial.portable = o.common.portable;
    ensure!(
        !initial.portable || !(o.login() || o.common.codex || o.common.claude),
        "portable installs do not register external integrations"
    );
    if let Some(dir) = o
        .common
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
    let role = if client {
        "Client"
    } else if o.role == Role::Headless {
        "Headless"
    } else {
        "Desktop"
    };
    eprintln!(
        "Install     {role}{}",
        if initial.portable { " (portable)" } else { "" }
    );
    eprintln!("Executable  {}", p.executable.display());
    if !initial.portable {
        eprintln!("Install Bash and Zsh completions");
    }
    #[cfg(feature = "server")]
    let plan = if client {
        None
    } else {
        eprintln!("Models      {}", initial.models_dir.display());
        Some(selection::choose(&initial, o).await?)
    };
    if o.login() {
        eprintln!("Enable systemd login service");
    } else if o.local.startup.is_some() && initial.files.values().any(|e| e.kind == Kind::Service) {
        eprintln!("Disable and remove the managed systemd login service");
    }
    if o.common.codex || o.common.claude {
        eprintln!("Register selected MCP integrations");
    }
    for path in integrations::selected_skills(&initial, o)? {
        eprintln!("Install or update skill {}", path.display());
    }
    ensure!(
        o.common.yes || confirm("Proceed with installation?")?,
        "cancelled"
    );
    initial.mkdir(&p.state)?;
    let guard = Manifest::lock(&p)?;
    if !absent(&p.manifest())? {
        let old = Manifest::load(&p)?;
        ensure!(
            old.checksum_matches(&initial),
            "installation changed during setup, retry"
        );
        ensure!(
            !o.common.portable || old.portable,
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
    m.headless = o.role == Role::Headless;
    m.with_import = o.local.with_import;
    let config = m.paths.config.clone();
    m.mkdir(&config)?;
    install_binary(&mut m, &env::current_exe()?)?;
    integrations::shortcut(&mut m)?;
    completions::install(&mut m)?;
    drop(idle);
    drop(guard);
    provision(
        &p,
        o,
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
    if client
        && client::Settings::load(&p.config.join(client::SETTINGS_FILE))?
            .server
            .is_none()
    {
        eprintln!("Connect with kirika config --server HOST:PORT --token-file PATH");
    } else if client {
        eprintln!("Check the remote connection with kirika doctor remote");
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
    o: &Options,
    #[cfg(feature = "server")] plan: Option<selection::Plan>,
) -> Result<()> {
    let _guard = Manifest::lock(p)?;
    let m = Manifest::load(p)?;
    if m.client {
        drop(_guard);
        if !o.settings.is_empty() {
            client::configure(&o.settings, false)?;
        }
        return Ok(());
    }
    #[cfg(feature = "server")]
    {
        let mut m = m;
        let plan = match plan {
            Some(p) => p,
            None => selection::choose(&m, o).await?,
        };
        let cfg = desktop::prepare(&mut m, plan).await?;
        drop(_guard);
        // Voice, token and cache writes acquire the manifest lock themselves.
        let (dir, _worker) = crate::worker_lock()?;
        configure::local(&dir, &cfg, m.headless).await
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
    provision(
        &p,
        &Options {
            common: Common {
                yes: true,
                ..Default::default()
            },
            ..Default::default()
        },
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
