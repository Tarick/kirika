//! Resolve local startup only after a refused connection. A managed unit must
//! still match the installation receipt and the user manager's loaded unit.
use super::*;
use std::process::Stdio;

pub enum Launch {
    Disabled,
    Native { headless: bool },
    Systemd,
}

pub async fn launch(port: u16) -> Result<Launch> {
    let state = paths::xdg("XDG_STATE_HOME", ".local/state")?;
    if absent(&state.join("installation.json"))? {
        return Ok(Launch::Native { headless: false });
    }
    let m = Manifest::load(&Paths::current()?)?;
    if m.client || m.manual_start {
        return Ok(Launch::Disabled);
    }
    let Some((unit, entry)) = m.files.iter().find(|(_, e)| e.kind == Kind::Service) else {
        return Ok(Launch::Native {
            headless: m.headless,
        });
    };
    ensure!(
        port == crate::protocol::DEFAULT_PORT,
        "managed kirika.service uses the default port"
    );
    entry.check(unit)?;
    let out = crate::process::child("systemctl")
        .stdin(Stdio::null())
        .args(integrations::SHOW_UNIT)
        .output()
        .await
        .context("check user service with systemctl")?;
    integrations::check_unit(unit, out)?;
    let out = crate::process::child("systemctl")
        .args(["--user", "start", "kirika.service"])
        .stdin(Stdio::null())
        .output()
        .await?;
    ensure!(
        out.status.success(),
        "could not start kirika.service, check journalctl --user -u kirika.service"
    );
    Ok(Launch::Systemd)
}
