use super::*;
use serde_json::json;
use std::{fs, os::unix::fs::PermissionsExt};

#[tokio::test]
async fn saved_settings_are_private_and_independent_of_the_worker() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let dir = root.join("kirika");
    let path = dir.join("client.json");
    let token = root.join("desktop.token");
    let cmd = || kirika(root);
    let empty = cmd().arg("config").output().await?;
    assert!(empty.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&empty.stdout)?, json!({}));
    assert!(!dir.exists());

    let secret = "a".repeat(43);
    fs::write(&token, &secret)?;
    fs::set_permissions(&token, fs::Permissions::from_mode(0o600))?;
    let saved = cmd()
        .current_dir(root)
        .args([
            "config",
            "--server",
            "desktop.local:9000",
            "--token-file",
            "desktop.token",
        ])
        .output()
        .await?;
    ensure!(
        saved.status.success(),
        "{}",
        String::from_utf8_lossy(&saved.stderr)
    );
    assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
    assert!(!dir.join("config.toml").exists());
    assert!(!dir.join("worker.lock").exists());
    assert!(!dir.join("token").exists());
    let original = fs::read_to_string(&path)?;
    assert_eq!(
        serde_json::from_str::<Value>(&original)?,
        json!({"server":"desktop.local:9000","token_file":token})
    );

    for args in [
        ["config", "--server", "https://user:password@host"],
        ["config", "--server", "0.0.0.0"],
        ["config", "--token-file", ""],
        ["config", "--playback", "elsewhere"],
    ] {
        let failed = cmd().args(args).output().await?;
        assert!(!failed.status.success());
        assert!(!String::from_utf8_lossy(&failed.stderr).contains("password"));
    }
    for args in [
        ["--server", "desktop", "config", "--reset"],
        ["config", "--reset", "--token-file", "other"],
        ["config", "--reset", "--playback", "client"],
    ] {
        assert!(!cmd().args(args).output().await?.status.success());
    }
    assert_eq!(fs::read_to_string(&path)?, original);

    fs::write(dir.join("config.toml"), "desktop config")?;
    let update = cmd()
        .env("KIRIKA_TOKEN_FILE", "temporary")
        .env("KIRIKA_PLAYBACK", "client")
        .args(["config", "--server", "https://desktop.local"])
        .output()
        .await?;
    assert!(update.status.success());
    let shown = cmd()
        .env("KIRIKA_SERVER", "override")
        .arg("config")
        .output()
        .await?;
    assert_eq!(
        serde_json::from_slice::<Value>(&shown.stdout)?,
        json!({"server":"https://desktop.local","token_file":token})
    );
    let playback = cmd()
        .args(["config", "--playback", "client"])
        .output()
        .await?;
    assert!(playback.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&path)?)?,
        json!({"server":"https://desktop.local","token_file":token,"playback":"client"})
    );
    assert!(
        cmd()
            .args(["config", "--reset"])
            .output()
            .await?
            .status
            .success()
    );
    assert!(!path.exists());
    assert_eq!(fs::read_to_string(token)?, secret);
    assert_eq!(
        fs::read_to_string(dir.join("config.toml"))?,
        "desktop config"
    );
    Ok(())
}

#[tokio::test]
async fn invalid_client_settings_fail_before_connecting() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir(root.join("kirika"))?;
    let path = root.join("kirika/client.json");
    for bad in [
        "{",
        r#"{"token":"private-value"}"#,
        r#"{"token_file":"relative.token"}"#,
        r#"{"server":"https://user:private-value@desktop"}"#,
        r#"{"playback":"private-value"}"#,
    ] {
        fs::write(&path, bad)?;
        for action in ["status", "mcp"] {
            let result = kirika(root).arg(action).output().await?;
            assert!(!result.status.success());
            let error = String::from_utf8_lossy(&result.stderr);
            assert!(error.contains("client.json"), "{error}");
            assert!(!error.contains("private-value"));
        }
    }
    assert!(
        kirika(root)
            .args(["config", "--reset"])
            .output()
            .await?
            .status
            .success()
    );
    assert!(!path.exists());
    Ok(())
}
