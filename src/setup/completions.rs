//! Shell integrations live in the user's data directory, even with --home.
use super::*;
use clap::CommandFactory;
use clap_complete::Shell;

const SCRIPTS: [(Shell, &str); 2] = [
    (Shell::Bash, "bash-completion/completions/kirika"),
    (Shell::Zsh, "zsh/site-functions/_kirika"),
];

pub(super) fn paths(m: &Manifest) -> Result<[(Shell, PathBuf); 2]> {
    // Existing v1 receipts already store the full paths. Recover the original
    // shared root from one entry and validate both against the same layout.
    let root = if m.paths.home.is_none() {
        m.paths
            .data
            .parent()
            .context("missing data directory")?
            .to_owned()
    } else if let Some((path, _)) = m.files.iter().find(|(_, e)| e.kind == Kind::Completion) {
        let root = SCRIPTS
            .iter()
            .find_map(|(_, relative)| {
                let relative = Path::new(relative);
                if !path.ends_with(relative) {
                    return None;
                }
                path.ancestors().nth(relative.components().count())
            })
            .context("invalid completion path in installation record")?;
        paths::absolute(root)?
    } else {
        paths::standard("XDG_DATA_HOME", ".local/share")?
    };
    Ok(SCRIPTS.map(|(shell, relative)| (shell, root.join(relative))))
}

pub fn print(shell: Shell) {
    clap_complete::generate(
        shell,
        &mut crate::Cli::command(),
        "kirika",
        &mut io::stdout(),
    );
}

pub fn install(m: &mut Manifest) -> Result<()> {
    if m.portable {
        return Ok(());
    }
    ensure!(
        m.files
            .get(&m.paths.executable)
            .is_some_and(|e| e.kind == Kind::Binary),
        "cannot generate completions with an untracked executable"
    );
    // Repair can be invoked by a different build with different features.
    let exe = m.paths.executable.clone();
    for (shell, path) in paths(m)? {
        m.install_generated(&path, Kind::Completion, || {
            let out = Command::new(&exe)
                .args(["completions", &shell.to_string()])
                .output()
                .context("generate completions with installed Kirika")?;
            ensure!(
                out.status.success() && !out.stdout.is_empty(),
                "installed Kirika could not generate {shell} completions: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
            Ok(out.stdout)
        })?;
    }
    Ok(())
}
