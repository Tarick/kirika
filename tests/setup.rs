//! Exercise the real installed executable without touching the host profile.
#[cfg(feature = "server")]
#[path = "fixtures/gguf.rs"]
mod gguf;
use anyhow::{Result, ensure};
use serde_json::Value;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::{Command, Output},
};
use tempfile::tempdir;

const BIN: &str = env!("CARGO_BIN_EXE_kirika");
const CODEX_SKILL: &str = ".agents/skills/kirika-mcp/SKILL.md";
const CLAUDE_SKILL: &str = ".claude/skills/kirika-mcp/SKILL.md";
const SKILL: &str = include_str!("../skills/kirika-mcp/SKILL.md");

fn run(root: &Path, exe: impl AsRef<Path>, args: &[&str]) -> Command {
    let mut cmd = Command::new(exe.as_ref());
    cmd.env_clear()
        .current_dir(root)
        .env("HOME", root)
        .env("PATH", "/usr/bin:/bin")
        .args(args);
    cmd
}

fn ok(cmd: &mut Command) -> Result<Output> {
    let out = cmd.output()?;
    ensure!(
        out.status.success(),
        "{cmd:?}: {} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(out)
}

#[test]
fn paths_selects_compact_json_for_pipes_and_honors_output_flags() -> Result<()> {
    let temp = tempdir()?;
    let paths = |args: &[&str]| -> Result<String> {
        let mut cmd = run(temp.path(), BIN, &["paths"]);
        Ok(String::from_utf8(ok(cmd.args(args))?.stdout)?)
    };
    let compact = paths(&[])?;
    let pretty = paths(&["--json"])?;
    let info: Value = serde_json::from_str(&compact)?;
    assert_eq!(compact, format!("{info}\n"));
    assert_eq!(pretty, format!("{info:#}\n"));
    let plain = paths(&["--plain"])?;
    assert!(plain.contains("Config") && plain.contains(info["config"].as_str().unwrap()));
    assert!(!plain.contains('\u{1b}'));
    Ok(())
}

#[test]
fn setup_reuses_the_installed_client_and_merges_only_explicit_changes() -> Result<()> {
    let temp = tempdir()?;
    let root = temp.path();
    ok(&mut run(
        root,
        BIN,
        &[
            "config",
            "--home",
            "app",
            "--server",
            "desktop:9000",
            "--token-file",
            "private.token",
            "--playback",
            "client",
        ],
    ))?;
    let exe = root.join("app/bin/kirika");
    let settings = root.join("app/config/client.json");
    let before = fs::read(&settings)?;
    ok(&mut run(
        root,
        BIN,
        &["setup", "--yes", "--home", "app", "--portable"],
    ))?;
    assert_eq!(fs::read(&settings)?, before);
    let output = ok(&mut run(root, &exe, &["setup", "--yes"]))?;
    assert!(!String::from_utf8(output.stderr)?.contains("Connect with kirika config"));
    assert_eq!(fs::read(&settings)?, before);
    ok(&mut run(
        root,
        &exe,
        &["setup", "client", "--yes", "--playback", "both"],
    ))?;
    let after: Value = serde_json::from_slice(&fs::read(settings)?)?;
    assert_eq!(after["server"], "desktop:9000");
    assert_eq!(
        after["token_file"],
        root.join("private.token").to_str().unwrap()
    );
    assert_eq!(after["playback"], "both");
    assert!(!root.join(".local").exists());
    assert!(!root.join("app/engines").exists());
    let invalid = run(root, &exe, &["setup", "--yes", "--engine", "worker"]).output()?;
    assert!(!invalid.status.success());
    Ok(())
}

#[test]
fn portable_client_round_trip_and_relocation() -> Result<()> {
    let t = tempdir()?;
    let root = t.path();
    let home = root.join("private install");
    let weights = root.join("shared");
    fs::create_dir(&weights)?;
    fs::write(weights.join("something.gguf"), b"preserve")?;
    ok(&mut run(
        root,
        BIN,
        &[
            "setup",
            "--client",
            "--portable",
            "--yes",
            "--home",
            "private install",
            "--models-dir",
            "shared",
            "--server",
            "localhost:8765",
        ],
    ))?;
    let exe = home.join("bin/kirika");
    ensure!(!root.join(".local").exists());
    assert!(!root.join(CODEX_SKILL).exists() && !root.join(CLAUDE_SKILL).exists());
    let paths: Value =
        serde_json::from_slice(&ok(&mut run(root, &exe, &["paths", "--json"]))?.stdout)?;
    assert_eq!(paths["models"], weights.to_str().unwrap());
    assert!(home.join("config/client.json").exists());
    fs::write(home.join("keep.txt"), "private")?;
    ok(&mut run(
        root,
        &exe,
        &["setup", "--move-home", "moved", "--yes"],
    ))?;
    let moved = root.join("moved/bin/kirika");
    assert!(!exe.exists());
    assert!(home.join("keep.txt").is_file());
    let state = root.join("moved/state/installation.json");
    let before = fs::read(&state)?;
    ok(&mut run(
        root,
        &moved,
        &["uninstall", "--purge", "--dry-run"],
    ))?;
    assert_eq!(before, fs::read(&state)?);
    ok(&mut run(root, &moved, &["uninstall", "--yes"]))?;
    assert!(!moved.exists());
    assert!(root.join("moved/config/client.json").exists());
    ok(&mut run(
        root,
        BIN,
        &["--home", "moved", "setup", "--client", "--yes"],
    ))?;
    ok(&mut run(root, &moved, &["repair"]))?;
    ok(&mut run(root, &moved, &["uninstall", "--purge", "--yes"]))?;
    assert!(!root.join("moved/config/client.json").exists());
    assert!(!state.exists());
    assert_eq!(fs::read(weights.join("something.gguf"))?, b"preserve");
    Ok(())
}

#[test]
fn shell_completions_follow_the_build_and_survive_until_uninstall() -> Result<()> {
    let t = tempdir()?;
    let root = t.path();
    let data = root.join("user data");
    let bash = data.join("bash-completion/completions/kirika");
    let zsh = data.join("zsh/site-functions/_kirika");
    let invoke = |args: &[&str]| ok(run(root, BIN, args).env("XDG_DATA_HOME", &data));
    invoke(&["setup", "--client", "--yes"])?;
    assert!(!root.join(CODEX_SKILL).exists() && !root.join(CLAUDE_SKILL).exists());
    let script = fs::read_to_string(&bash)?;
    assert_eq!(
        String::from_utf8(invoke(&["completions", "bash"])?.stdout)?,
        script
    );
    assert!(script.contains("_kirika"));
    assert!(fs::read_to_string(&zsh)?.starts_with("#compdef kirika"));
    for path in [&bash, &zsh] {
        let text = fs::read_to_string(path)?;
        assert!(text.contains("speak") && text.contains("--dry-run"));
        assert_eq!(text.contains("--simulate"), cfg!(feature = "server"));
    }
    fs::remove_file(&bash)?;
    invoke(&["repair"])?;
    assert_eq!(fs::read_to_string(&bash)?, script);
    let preview = invoke(&["uninstall", "--dry-run"])?;
    let plan = String::from_utf8(preview.stdout)?;
    for path in [&bash, &zsh] {
        assert!(plan.contains(&format!("Remove  {}", path.display())));
        assert!(path.is_file());
    }
    invoke(&["uninstall", "--yes"])?;
    assert!(!bash.exists() && !zsh.exists());
    Ok(())
}

#[test]
fn agent_skills_follow_registration_and_survive_release_updates() -> Result<()> {
    let t = tempdir()?;
    let root = t.path();
    let path = format!("{}:/usr/bin:/bin", root.display());
    let codex = root.join(CODEX_SKILL);
    let claude = root.join(CLAUDE_SKILL);
    let exe = root.join(".local/bin/kirika");
    // Setup owns the Codex registration. Claude already points at this binary.
    for (tool, script) in [
        (
            "codex",
            r#"#!/bin/sh
case "$2" in
    get) echo "No MCP server" >&2; exit 1 ;;
    add) touch "$HOME/registered" ;;
    *) exit 1 ;;
esac
"#,
        ),
        (
            "claude",
            r#"#!/bin/sh
[ "$2" = get ] || exit 1
printf 'Scope: User\nCommand: %s/.local/bin/kirika\nArgs: mcp\n' "$HOME"
"#,
        ),
        (
            "curl",
            r#"#!/bin/sh
set -eu
while [ "$1" != "-o" ]; do shift; done
case "$2" in
    */SHA256SUMS) sha256sum "$RELEASE" | awk -v arch="$(uname -m)" '{print $1 "  kirika-client-linux-" arch}' > "$2" ;;
    *) cp "$RELEASE" "$2" ;;
esac
"#,
        ),
    ] {
        fs::write(root.join(tool), script)?;
        fs::set_permissions(root.join(tool), fs::Permissions::from_mode(0o700))?;
    }
    // A registration without a managed skill also represents a pre-skill install.
    fs::create_dir_all(codex.parent().unwrap())?;
    fs::write(&codex, "my skill")?;
    ok(run(root, BIN, &["setup", "--client", "--yes", "--codex"]).env("PATH", &path))?;
    assert!(root.join("registered").exists());
    assert_eq!(fs::read_to_string(&codex)?, "my skill");
    assert!(!claude.exists());
    ok(run(root, &exe, &["setup", "--client", "--yes", "--claude"]).env("PATH", &path))?;
    assert_eq!(fs::read_to_string(&claude)?, SKILL);
    fs::remove_file(&codex)?;
    fs::remove_file(&claude)?;
    ok(run(root, &exe, &["update"])
        .env("PATH", &path)
        .env("RELEASE", BIN))?;
    assert_eq!(fs::read_to_string(&codex)?, SKILL);
    assert_eq!(fs::read_to_string(&claude)?, SKILL);
    fs::remove_file(&claude)?;
    ok(run(root, &exe, &["repair"]).env("PATH", &path))?;
    assert_eq!(fs::read_to_string(&claude)?, SKILL);
    fs::write(&codex, "edited")?;
    ok(&mut run(root, &exe, &["setup", "--client", "--yes"]))?;
    assert_eq!(fs::read_to_string(&codex)?, "edited");
    let out = run(root, &exe, &["uninstall", "--yes"])
        .env("PATH", &path)
        .output()?;
    assert!(!out.status.success());
    assert!(String::from_utf8(out.stdout)?.contains("changed or unsafe"));
    assert_eq!(fs::read_to_string(&codex)?, "edited");
    assert!(!claude.exists());
    Ok(())
}

#[test]
fn custom_home_keeps_completion_paths_and_forgets_reset_settings() -> Result<()> {
    let temp = tempdir()?;
    let root = temp.path();
    let data = root.join("original");
    let home = root.join("app");
    let exe = home.join("bin/kirika");
    let bash = data.join("bash-completion/completions/kirika");
    ok(run(
        root,
        BIN,
        &[
            "setup",
            "--home",
            "app",
            "--client",
            "--yes",
            "--server",
            "localhost",
        ],
    )
    .env("XDG_DATA_HOME", &data))?;
    let script = fs::read(&bash)?;
    fs::remove_file(&bash)?;
    let invoke = |args: &[&str]| ok(&mut run(root, &exe, args));
    invoke(&["paths", "--json"])?;
    invoke(&["config", "--reset"])?;
    assert!(!home.join("config/client.json").exists());
    invoke(&["repair"])?;
    assert_eq!(fs::read(&bash)?, script);
    assert!(
        !root
            .join(".local/share/bash-completion/completions/kirika")
            .exists()
    );
    invoke(&["uninstall", "--purge", "--yes"])?;
    assert!(!bash.exists());
    Ok(())
}

#[test]
fn setup_and_removal_preserve_unowned_and_edited_completions() -> Result<()> {
    let t = tempdir()?;
    let root = t.path();
    let bash = root.join(".local/share/bash-completion/completions/kirika");
    let zsh = root.join(".local/share/zsh/site-functions/_kirika");
    fs::create_dir_all(bash.parent().unwrap())?;
    fs::write(&bash, "existing")?;
    let args = ["setup", "--yes", "--client"];
    ok(&mut run(root, BIN, &args))?;
    fs::write(&zsh, "edited")?;
    ok(&mut run(root, BIN, &args))?;
    let out = run(root, BIN, &["uninstall", "--purge", "--yes"]).output()?;
    assert!(!out.status.success());
    assert!(String::from_utf8(out.stdout)?.contains("changed or unsafe"));
    assert_eq!(fs::read_to_string(&bash)?, "existing");
    assert_eq!(fs::read_to_string(&zsh)?, "edited");
    Ok(())
}

#[test]
fn refuses_unowned_files_and_damaged_receipt() -> Result<()> {
    let t = tempdir()?;
    let root = t.path();
    let exe = root.join(".local/bin/kirika");
    fs::create_dir_all(exe.parent().unwrap())?;
    fs::write(&exe, b"mine")?;
    let args = ["setup", "--yes", "--client"];
    assert!(!run(root, BIN, &args).output()?.status.success());
    assert_eq!(fs::read(&exe)?, b"mine");
    fs::remove_file(&exe)?;
    ok(&mut run(root, BIN, &args))?;
    let receipt = root.join(".local/state/kirika/installation.json");
    let text = fs::read_to_string(&receipt)?;
    fs::write(&receipt, text.replace("binary", "personal"))?;
    let remove = ["uninstall", "--yes", "--purge"];
    assert!(!run(root, BIN, &remove).output()?.status.success());
    assert!(exe.exists());
    fs::write(&receipt, text)?;
    fs::write(&exe, "new version by user")?;
    assert!(!run(root, BIN, &remove).output()?.status.success());
    assert_eq!(fs::read(&exe)?, b"new version by user");
    Ok(())
}

#[test]
fn shortcuts_and_symlinked_parents_are_safe() -> Result<()> {
    let t = tempdir()?;
    let root = t.path();
    ok(run(root, BIN, &["setup", "--yes", "--client"]).env("KIRIKA_HOME", root.join("custom")))?;
    let shortcut = root.join(".local/bin/kirika");
    assert!(shortcut.is_symlink());
    let paths: Value =
        serde_json::from_slice(&ok(&mut run(root, &shortcut, &["paths", "--json"]))?.stdout)?;
    assert_eq!(
        paths["config"],
        root.join("custom/config").to_str().unwrap()
    );
    let old = root.join("custom/bin");
    let outside = root.join("elsewhere");
    fs::rename(&old, &outside)?;
    symlink(&outside, &old)?;
    assert!(
        !run(
            root,
            BIN,
            &["--home", "custom", "uninstall", "--purge", "--yes"]
        )
        .output()?
        .status
        .success()
    );
    assert!(outside.join("kirika").exists());
    Ok(())
}

#[test]
fn bootstrap_checks_artifact_before_running_it() -> Result<()> {
    let t = tempdir()?;
    let root = t.path();
    let curl = root.join("curl");
    fs::write(
        &curl,
        r#"#!/bin/bash
set -eu
file=${!#}
file=${file##*/}
while [[ "$1" != "-o" ]]; do shift; done
if [[ $file == SHA256SUMS ]]; then
    printf '%064d  kirika-client-linux-%s\n' 0 "$(uname -m)" > "$2"
else
    printf '#!/bin/bash\ntouch EXECUTED\n' > "$2"
fi
"#,
    )?;
    fs::set_permissions(&curl, fs::Permissions::from_mode(0o755))?;
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("install.sh");
    let out = run(root, "/bin/bash", &[])
        .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
        .arg(script)
        .args(["--client", "--yes"])
        .output()?;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("FAILED"));
    assert!(!root.join("EXECUTED").exists());
    Ok(())
}

#[cfg(all(feature = "server", target_arch = "x86_64"))]
#[test]
fn bad_worker_archive_is_never_extracted_and_partial_can_be_cleaned() -> Result<()> {
    let t = tempdir()?;
    let root = t.path();
    let curl = root.join("curl");
    fs::write(
        &curl,
        r#"#!/bin/sh
set -eu
while [ "$1" != "-o" ]; do shift; done
printf invalid >> "$2"
"#,
    )?;
    fs::set_permissions(&curl, fs::Permissions::from_mode(0o700))?;
    let out = run(
        root,
        BIN,
        &[
            "setup",
            "--home",
            "portable",
            "--portable",
            "--headless",
            "--backend",
            "vulkan",
            "--yes",
        ],
    )
    .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
    .output()?;
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    ensure!(err.contains("checksum mismatch"), "{err}");
    assert!(
        !root
            .join("portable/engines/vulkan/audiocpp_server")
            .exists()
    );
    let downloads = root.join("portable/cache/downloads");
    let partial = fs::read_dir(&downloads)?.next().unwrap()?.path();
    assert_eq!(fs::read(&partial)?, b"invalid");
    ok(&mut run(
        root,
        BIN,
        &["--home", "portable", "uninstall", "--yes"],
    ))?;
    assert!(!partial.exists());
    Ok(())
}

#[cfg(feature = "server")]
#[test]
fn catalog_downloads_are_verified_resumable_and_separate_from_registration() -> Result<()> {
    use sha2::{Digest, Sha256};
    let temp = tempdir()?;
    let root = temp.path();
    let home = root.join("app");
    let command = |args: &[&str]| {
        let mut cmd = run(root, BIN, &["--home", "app"]);
        cmd.env("PATH", format!("{}:/usr/bin:/bin", root.display()))
            .args(args);
        cmd
    };
    let info: Value = serde_json::from_slice(&ok(&mut command(&["models", "catalog"]))?.stdout)?;
    assert_eq!(info["models"]["qwen-voicedesign"]["purpose"], "design");
    assert_eq!(info["models"]["qwen-base-bf16"]["purpose"], "training");
    assert!(!home.exists());

    // Create a receipt without installing a live worker.
    ok(&mut command(&[
        "setup",
        "client",
        "--portable",
        "--yes",
        "--server",
        "localhost:8765",
    ]))?;
    let config = home.join("config/config.toml");
    let initial = format!(
        "model_family='kokoro'\nmodel={:?}\nvoice_dir={:?}\n",
        root.join("old.gguf"),
        home.join("voices")
    );
    let weights = gguf::tagged("kokoro_tts");
    fs::write(root.join("old.gguf"), &weights)?;
    let size = weights.len();
    let digest = format!("{:x}", Sha256::digest(&weights));
    fs::write(&config, &initial)?;
    let catalog = home.join("config/models.toml");
    let hash = format!("{:x}", Sha256::digest(b"test"));
    let extension = format!(
        r#"
[models.tiny]
family = "kokoro"
format = "gguf"
purpose = "inference"
source = "https://example.invalid/pinned"
filename = "small.gguf"
size = {size}
sha256 = "{digest}"

[models.snapshot]
family = "qwen3-tts"
format = "safetensors"
purpose = "training"
source = "https://example.invalid/snapshot"
filename = "base"
size = 8
[models.snapshot.files]
main = {{ filename = "weights.safetensors", size = 4, sha256 = "{hash}" }}
nested = {{ filename = "codec/weights.safetensors", size = 4, sha256 = "{hash}" }}
"#
    );
    fs::write(&catalog, &extension)?;
    let curl = root.join("curl");
    fs::write(
        &curl,
        r#"#!/bin/sh
set -eu
while [ "$1" != "-o" ]; do shift; done
echo "$3" >> calls
case "$3" in
    https://example.invalid/pinned/small.gguf)
        if [ ! -s "$2" ]; then head -c 2 old.gguf > "$2"; exit 18; fi
        tail -c +3 old.gguf >> "$2" ;;
    https://example.invalid/snapshot/*) printf test > "$2" ;;
    *) exit 1 ;;
esac
"#,
    )?;
    fs::set_permissions(&curl, fs::Permissions::from_mode(0o700))?;
    for id in ["qwen-voicedesign", "qwen-base-bf16", "unverified"] {
        let out = command(&["models", "add", "other", "--download", id]).output()?;
        assert!(!out.status.success());
        let msg = String::from_utf8(out.stderr)?;
        ensure!(
            msg.contains("only inference") || msg.contains("unknown package"),
            "{msg}"
        );
    }
    assert!(!root.join("calls").exists());
    let download = ["models", "download", "tiny"];
    let model = home.join("models/catalog/tiny/small.gguf");
    assert!(!command(&download).output()?.status.success());
    assert!(!model.exists());
    let downloaded = ok(&mut command(&download))?;
    assert_eq!(
        String::from_utf8(downloaded.stdout)?.trim(),
        model.to_str().unwrap()
    );
    assert_eq!(fs::read(&model)?, weights);
    ok(&mut command(&["models", "download", "snapshot"]))?;
    let snapshot = home.join("models/catalog/snapshot/base");
    assert_eq!(
        fs::read(snapshot.join("codec/weights.safetensors"))?,
        b"test"
    );
    assert_eq!(fs::read_to_string(&config)?, initial);
    ok(&mut command(&[
        "models",
        "add",
        "extra",
        "--download",
        "tiny",
        "--prefix",
        "x-",
    ]))?;
    let registered: Value =
        serde_json::from_slice(&ok(&mut command(&["models", "inspect", "extra"]))?.stdout)?;
    assert_eq!(registered["path"], model.to_str().unwrap());
    assert_eq!(fs::read_to_string(root.join("calls"))?.lines().count(), 4);
    fs::write(&model, b"edit")?;
    assert!(!command(&download).output()?.status.success());
    assert_eq!(fs::read(&model)?, b"edit");
    fs::write(&catalog, "malformed")?;
    assert!(!command(&["models", "catalog"]).output()?.status.success());
    // Receipt validation and removal must not depend on the current catalog.
    let removal = command(&["uninstall", "--remove-models", "--yes"]).output()?;
    assert!(!removal.status.success());
    assert!(!snapshot.join("codec/weights.safetensors").exists());
    assert_eq!(fs::read(&model)?, b"edit");
    Ok(())
}
