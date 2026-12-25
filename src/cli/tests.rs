use super::*;
use anyhow::Result;
use clap::CommandFactory;

#[test]
fn valid_command_tree() {
    Cli::command().debug_assert();
}

#[test]
fn configuration_and_voice_generation_are_separate_commands() -> Result<()> {
    let parse = |args: &str| parse_cli(["kirika"].into_iter().chain(args.split_whitespace()));
    for args in [
        "init",
        "init --voice test",
        "setup --configure-only",
        "setup client --configure-only",
        "setup headless --cuda-engine worker",
        "setup local --configure-only --seed 77",
        "setup local --configure-only --voice ../unsafe",
        "setup headless --configure-only --speaker Vivian",
        "setup local --configure-only --speaker-instructions",
        "setup local --configure-only --model m --speaker Vivian --voice test",
        "voices create demo",
        "voices create demo --designer qwen-voicedesign",
        "voices create demo --designer qwen3-tts-1.7b-voicedesign --description narrator",
        "setup --model-family qwen3-tts-0.6b",
        "models add demo --model local.gguf --model-family higgs",
    ] {
        assert!(parse(args).is_err(), "{args}");
    }
    for arg in [
        "--portable",
        "--models-dir dir",
        "--codex",
        "--claude",
        "--with-import",
        "--startup manual",
        "--systemd",
    ] {
        assert!(
            parse(&format!("setup headless --configure-only {arg}")).is_err(),
            "{arg}"
        );
    }
    #[cfg(feature = "server")]
    for args in [
        "setup local --configure-only --cuda-engine cuda --vulkan-engine vulkan",
        "setup headless --configure-only --model m --speaker Vivian --speaker-instructions",
        "voices create demo --designer higgs --seed 77",
        "voices create demo --designer higgs --emotions all",
        "voices create demo --description narrator",
        "voices create demo --designer qwen-voicedesign --description narrator",
    ] {
        parse(args)?;
    }
    Ok(())
}

#[test]
fn voice_listing_has_one_cli_spelling() {
    assert!(Cli::try_parse_from(["kirika", "voices", "list", "--json"]).is_ok());
    assert!(Cli::try_parse_from(["kirika", "list-voices"]).is_err());
    assert!(Cli::try_parse_from(["kirika", "voice", "list"]).is_err());
}

#[test]
fn voice_listing_rejects_conflicting_sources() {
    let parse = |args: &str| {
        parse_cli(
            ["kirika", "voices", "list"]
                .into_iter()
                .chain(args.split_whitespace()),
        )
    };
    for flag in ["--local", "--remote"] {
        assert_eq!(parse(flag).is_ok(), cfg!(feature = "server"));
    }
    for args in [
        "--remote",
        "--server host",
        "--port 9000",
        "--token-file /tmp/token",
    ] {
        assert!(parse(&format!("--local {args}")).is_err());
    }
}

#[test]
fn local_import_and_inspection_require_the_voices_subcommand() {
    let parse = |args: &str| parse_cli(["kirika"].into_iter().chain(args.split_whitespace()));
    for args in [
        "voices import demo --source .",
        "voices import --emotions all --fill-missing --source . --language ja --backend cpu demo",
        "--backend gpu voices import demo --source . --fill-missing",
        "voices import demo --source . --higgs-model model.gguf --backend gpu --device auto",
        "voices verify demo",
        "voices verify demo --base dir --synthesize hello --backend cpu",
        "voices inspect demo --json",
    ] {
        assert_eq!(parse(args).is_ok(), cfg!(feature = "server"), "{args}");
    }
    for args in [
        "import-voice --name demo --source .",
        "inspect-voice demo --json",
        "voices import --name demo --source .",
        "voices import demo --source . --emotions all --device cuda0",
        "voices import demo --source . --fill-missing --backend invalid",
        "voices verify demo --base dir --backend gpu",
        "voices verify demo --base dir --device auto",
    ] {
        assert!(parse(args).is_err(), "{args}");
    }
}

#[test]
fn report_commands_accept_one_output_override() -> Result<()> {
    for command in [
        "voices list",
        "queue",
        "status",
        "status job",
        "paths",
        "doctor",
        "doctor remote",
        #[cfg(feature = "server")]
        "doctor local",
        #[cfg(feature = "server")]
        "models list",
        #[cfg(feature = "server")]
        "models catalog",
        #[cfg(feature = "server")]
        "models inspect custom",
        #[cfg(feature = "server")]
        "voices inspect",
    ] {
        let args = || ["kirika"].into_iter().chain(command.split_whitespace());
        parse_cli(args().chain(["--plain"]))?;
        parse_cli(args().chain(["--json"]))?;
        let err = parse_cli(args().chain(["--plain", "--json"]))
            .err()
            .unwrap();
        assert_eq!(
            err.kind(),
            clap::error::ErrorKind::ArgumentConflict,
            "{command}"
        );
    }
    assert!(parse_cli(["kirika", "stop", "--plain"]).is_err());
    assert!(parse_cli(["kirika", "mcp", "--json"]).is_err());
    Ok(())
}

#[test]
fn help_and_parsing_scope_shared_options_to_the_commands_that_use_them() {
    use clap::error::ErrorKind;

    let check = |command: &str, expected: &str| {
        let args = || ["kirika"].into_iter().chain(command.split_whitespace());
        let help = parse_cli(args().chain(["--help"])).err().unwrap();
        assert_eq!(help.kind(), ErrorKind::DisplayHelp);
        let help = help.to_string();
        for option in
            "--server --token-file --playback --backend --device --port".split_whitespace()
        {
            let supported = expected.split_whitespace().any(|f| f == &option[2..]);
            assert_eq!(
                help.split_whitespace().any(|s| s == option),
                supported,
                "{command} {option}"
            );
            if !supported {
                let error = parse_cli(args().chain([option, "1"])).err().unwrap();
                assert_eq!(
                    error.kind(),
                    ErrorKind::UnknownArgument,
                    "{command} {option}"
                );
            }
        }
    };
    for command in ["paths", "repair", "update", "uninstall"] {
        check(command, "");
    }
    for command in [
        "voices list",
        "status",
        "queue",
        "stop",
        "cancel",
        "mute",
        "unmute",
        "warmup",
    ] {
        check(command, "server token-file port");
    }
    check("config", "server token-file playback");
    check("mcp", "server token-file port playback");
    let inference = if cfg!(feature = "server") {
        "backend device"
    } else {
        ""
    };
    check("setup", &format!("server token-file playback {inference}"));
    check("setup client", "server token-file playback");
    check(
        "speak",
        if cfg!(feature = "server") {
            inference
        } else {
            "server token-file port playback"
        },
    );
    for command in ["notify", "doctor remote"] {
        check(command, "server token-file port playback");
    }
    check(
        "doctor",
        &format!("server token-file port playback {inference}"),
    );
    #[cfg(feature = "server")]
    {
        check("serve", "port backend device");
        check("serve simulate", "port");
        for command in ["setup local", "setup headless", "doctor local"] {
            check(command, inference);
        }
        for command in [
            "bench",
            "voices default",
            "voices create",
            "voices enrich",
            "voices import",
            "voices verify",
        ] {
            check(command, inference);
        }
        for command in [
            "shutdown",
            "models list",
            "models catalog",
            "models download",
            "models add",
            "models remove",
            "models inspect",
            "voices delete",
            "voices inspect",
            "voices preview",
            "voices train",
            "voices export",
        ] {
            check(command, "");
        }
    }
}

#[test]
fn option_order_does_not_bypass_validation() -> Result<()> {
    let parse = |args: &str| parse_cli(["kirika"].into_iter().chain(args.split_whitespace()));
    parse("--port=1234 voices --server host list")?;
    parse("--token-file file speak --http hello")?;
    #[cfg(feature = "server")]
    {
        parse("models catalog --json")?;
        parse("models download qwen-base-bf16")?;
        parse("models add demo --download user-defined")?;
        parse("models add demo --download qwen-custom-0.6b")?;
        parse("models add demo --download qwen-custom-1.7b --speaker-instructions")?;
        parse("voices export demo --register --alias trained")?;
    }
    for args in [
        "--playback client voices list",
        "--server host config --reset",
        "setup --move-home new --codex",
        "setup --move-home new --voice example",
        "setup --server host --engine example",
        "setup --playback client --languages en",
        "setup --backend cpu --server host",
        "--server host setup --move-models new",
        "--port 1234 config",
        "--playback client speak --http --output x.wav hi",
        "--backend cpu voices import demo --source .",
        "voices delete demo --method full",
        "voices create demo --description text --trained-only",
        "voices train demo --dry-run",
        "voices export demo --yes",
        "voices export demo --alias new",
        "voices train demo --register",
        "models add demo",
        "models add demo --model file --download kokoro",
        "models download",
        "models catalog --download kokoro",
        "models download example --alias example",
        "models add demo --model file --speaker one --voice two",
        "notify --model demo hello",
        "--backend cpu setup --client",
        "--device auto serve --simulate",
        "speak --http --backend auto hi",
        "doctor --remote-only --device auto",
        "doctor --local-only --server host",
    ] {
        assert!(parse(args).is_err(), "{args}");
    }
    #[cfg(feature = "server")]
    for args in ["speak --priority normal hi", "--server host speak hi"] {
        assert!(parse(args).is_err(), "{args}");
    }
    Ok(())
}

#[cfg(all(test, not(feature = "server")))]
#[test]
fn client_only_commands() -> Result<()> {
    for args in [
        &["status", "job-1"][..],
        &["mcp", "--server", "desktop:8765"],
        &["speak", "--event-id", "event-1", "Finished."],
        &["speak", "--http", "完了しました。"],
        &["speak", "--output", "test.wav", "test"],
        &["speak", "--wait", "--expires-in", "60s", "test"],
        &["queue"],
        &["cancel", "job-1"],
        &["doctor"],
    ] {
        parse_cli(["kirika"].into_iter().chain(args.iter().copied()))?;
    }
    for args in [
        &["init"][..],
        &["voices", "train", "demo"],
        &["voices", "delete", "demo", "--yes"],
        &["serve"],
        &["bench"],
        &["setup", "--headless"],
        &["setup", "--systemd"],
        &["setup", "--startup", "manual"],
        &["setup", "--model", "model.gguf"],
        &["setup", "--engine", "worker"],
        &["setup", "--with-import"],
        &["doctor", "--headless"],
        &["doctor", "--local-only"],
        &["speak", "--backend", "cuda", "test"],
        &["speak", "--device", "auto", "test"],
        &["speak", "--seed", "1", "test"],
    ] {
        assert!(
            parse_cli(["kirika"].into_iter().chain(args.iter().copied())).is_err(),
            "{args:?}"
        );
    }
    Ok(())
}

#[test]
fn cli_converts_expiry_units_to_seconds() {
    for (value, seconds) in [("60", 60), ("60s", 60), ("5m", 300), ("1h", 3600)] {
        let cli = parse_cli(["kirika", "notify", "--expires-in", value, "Done."]).unwrap();
        let Action::Notify(args) = cli.command else {
            unreachable!()
        };
        assert_eq!(args.expires_in, Some(seconds));
    }
    for value in ["0s", "2d", "1.5h", "200000h", "18446744073709551615h"] {
        assert!(parse_cli(["kirika", "notify", "--expires-in", value, "Done."]).is_err());
    }
}

#[test]
fn compatibility_flags_select_the_same_help_and_parser() -> Result<()> {
    use clap::error::ErrorKind;
    let parse = |line: &str| parse_cli(["kirika"].into_iter().chain(line.split_whitespace()));
    let help = |line: &str| {
        let err = parse(&format!("{line} --help")).err().unwrap();
        assert_eq!(err.kind(), ErrorKind::DisplayHelp, "{line}");
        err.to_string()
    };
    for (old, new) in [
        ("speak --http", "notify"),
        ("setup --client", "setup client"),
        ("doctor --remote-only", "doctor remote"),
        ("doctor --remote", "doctor remote"),
        #[cfg(feature = "server")]
        ("setup --headless", "setup headless"),
        #[cfg(feature = "server")]
        ("serve --simulate", "serve simulate"),
        #[cfg(feature = "server")]
        ("doctor --local-only", "doctor local"),
        #[cfg(feature = "server")]
        ("doctor --local", "doctor local"),
    ] {
        assert_eq!(help(old), help(new));
    }
    for line in [
        "--server host setup client --yes",
        "setup --yes --client --home app --server host",
        "--port 8765 doctor remote --json",
        "doctor --json --remote-only",
        "notify --wait --priority urgent text",
        "speak text --http --wait",
        #[cfg(feature = "server")]
        "serve --port 0 --simulate --headless",
        #[cfg(feature = "server")]
        "setup --home app local --backend cpu",
    ] {
        parse(line)?;
    }
    for line in [
        "setup client --model x",
        "setup client --move-home x",
        "setup --client --headless",
        "setup --yes client",
        "setup local --server host",
        "setup headless --playback server",
        "doctor remote --backend cpu",
        "doctor local --playback client",
        "doctor --local-only --remote-only",
        "notify --seed 1 text",
        "notify --backend auto text",
        "notify --output x --playback client text",
        "serve --synthesis-ms 10",
        "serve simulate --device auto",
        "serve --simulate --idle-unload 10",
        "speak --http --http hello",
        #[cfg(feature = "server")]
        "speak --wait hello",
        #[cfg(feature = "server")]
        "speak --group work hello",
    ] {
        assert!(parse(line).is_err(), "{line}");
    }
    let literal = parse("speak -- --http")?;
    #[cfg(feature = "server")]
    let Action::Speak(args) = literal.command else {
        panic!("expected local speech")
    };
    #[cfg(not(feature = "server"))]
    let Action::Notify(args) = literal.command else {
        panic!("expected HTTP speech")
    };
    assert_eq!(args.speech.text, "--http");
    Ok(())
}

fn inventory(command: &clap::Command, path: &str, lines: &mut Vec<String>) {
    let help = parse_cli(path.split_whitespace().chain(["--help"]))
        .err()
        .unwrap();
    assert_eq!(help.kind(), clap::error::ErrorKind::DisplayHelp, "{path}");
    let help = help.to_string();
    let mut flags = Vec::new();
    for arg in command.get_arguments() {
        let mut name = if let Some(long) = arg.get_long() {
            let flag = format!("--{long}");
            let visible = !arg.is_hide_set() && !arg.is_hide_long_help_set();
            assert_eq!(
                help.split_whitespace().any(|word| word == flag),
                visible,
                "{path} {flag}"
            );
            flag
        } else {
            format!("<{}>", arg.get_id())
        };
        if let Some(short) = arg.get_short() {
            name.push_str(&format!("|-{short}"));
        }
        for alias in arg.get_all_aliases().unwrap_or_default() {
            name.push_str(&format!("|--{alias}"));
        }
        if arg.is_required_set() {
            name.push('!');
        }
        if arg.is_hide_set() {
            name.push_str("(hidden)");
        }
        assert_eq!(
            arg.is_global_set(),
            arg.get_long() == Some("home"),
            "{path} {name}"
        );
        flags.push(name);
    }
    flags.sort();
    let mut label = path.to_owned();
    for alias in command.get_all_aliases() {
        label.push_str(&format!("|{alias}"));
    }
    if command.is_hide_set() {
        label.push_str("(hidden)");
    }
    lines.push(format!("{label}  {}", flags.join(" ")));
    for sub in command
        .get_subcommands()
        .filter(|cmd| cmd.get_name() != "help")
    {
        inventory(sub, &format!("{path} {}", sub.get_name()), lines);
    }
}

#[test]
fn command_inventory() -> Result<()> {
    let mut command = Cli::command();
    command.build();
    let mut lines = Vec::new();
    inventory(&command, command.get_name(), &mut lines);
    lines.sort();
    let actual = lines.join("\n") + "\n";
    let variant = if cfg!(feature = "server") {
        "server"
    } else {
        "client"
    };
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("src/cli/{variant}.txt"));
    if std::env::var_os("KIRIKA_UPDATE_CLI").as_deref() == Some(std::ffi::OsStr::new("1")) {
        std::fs::write(&path, &actual)?;
    }
    let expected = std::fs::read_to_string(path)?;
    if expected != actual {
        let mut diff = String::new();
        for line in expected
            .lines()
            .filter(|line| !lines.iter().any(|s| s == line))
        {
            diff.push_str(&format!("- {line}\n"));
        }
        for line in lines
            .iter()
            .filter(|s| !expected.lines().any(|line| line == *s))
        {
            diff.push_str(&format!("+ {line}\n"));
        }
        panic!("Review changes to the {variant} CLI before updating its inventory\n{diff}");
    }
    Ok(())
}
