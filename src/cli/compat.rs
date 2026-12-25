//! Translate historical spellings only. The destination command still parses
//! every argument, including conflicts, values and the global --home.
use super::Cli;
use clap::Parser;
use std::ffi::OsString;

pub(crate) fn parse_cli(
    args: impl IntoIterator<Item = impl Into<OsString>>,
) -> Result<Cli, clap::Error> {
    let mut args: Vec<_> = args.into_iter().map(Into::into).collect();
    move_command_forward(&mut args, 1);
    let Some(command) = args.get(1).and_then(|s| s.to_str()) else {
        return Cli::try_parse_from(args);
    };
    let modes: &[(&str, &str)] = match command {
        "speak" => &[("--http", "notify")],
        "setup" => &[("--client", "client"), ("--headless", "headless")],
        "doctor" => &[
            ("--local-only", "local"),
            ("--local", "local"),
            ("--remote-only", "remote"),
            ("--remote", "remote"),
        ],
        "serve" => &[("--simulate", "simulate")],
        "voices" => &[],
        _ => return Cli::try_parse_from(args),
    };
    let speak = command == "speak";
    let legacy = args
        .iter()
        .enumerate()
        .skip(2)
        .take_while(|(_, arg)| *arg != "--")
        .find_map(|(index, arg)| {
            modes
                .iter()
                .find(|(flag, _)| arg == flag)
                .map(|(_, mode)| (index, *mode))
        });
    if let Some((index, mode)) = legacy {
        args.remove(index);
        if speak {
            args[1] = mode.into();
        } else {
            args.insert(2, mode.into());
        }
    } else if !speak {
        move_command_forward(&mut args, 2);
    }
    Cli::try_parse_from(args)
}

// These former global options consumed one value. Keep the list frozen so
// new options follow clap's normal command-first ordering.
fn move_command_forward(args: &mut [OsString], start: usize) {
    let mut index = start;
    while let Some(arg) = args.get(index) {
        let mut parts = arg.as_encoded_bytes().splitn(2, |&b| b == b'=');
        match parts.next() {
            Some(
                b"--home" | b"--server" | b"--token-file" | b"--playback" | b"--port"
                | b"--backend" | b"--device",
            ) => {
                index += if parts.next().is_some() { 1 } else { 2 };
            }
            _ => {
                if !arg.as_encoded_bytes().starts_with(b"-") {
                    args[start..=index].rotate_right(1);
                }
                break;
            }
        }
    }
}
