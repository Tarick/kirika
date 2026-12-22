# Use a desktop server from a laptop

Run speech synthesis on the desktop and send notifications from the laptop. Only the desktop needs the model. For laptop playback, install PipeWire’s `pw-play` on the laptop and run the client in your audio session.

## Connect over SSH

Start `kirika serve` on the desktop. If it has no audio device, use `kirika serve --headless`. Leave the server on its default loopback address. Open a tunnel from the laptop and keep it running.

```sh
ssh -N -L 9876:127.0.0.1:8765 user@desktop
```

Replace `user@desktop` with your SSH destination. Use `127.0.0.1:9876` in the [client configuration](#configure-the-laptop) below. You still need a copy of the server token.

## Listen on all IPv4 interfaces

Skip this section if you use the SSH tunnel. For a direct connection over a VPN, bind to the VPN address or use the following command to listen on **all IPv4 interfaces**.

```sh
kirika serve --bind 0.0.0.0 --port 8765
```

On the other machine, use the desktop's actual hostname or IP address as the destination. The wildcard `0.0.0.0` is only a listening address. Binding a single LAN address excludes loopback. The `--bind` option (alias `--host`) also works with `--simulate`.

**HTTP is unencrypted.** Restrict the port to trusted clients and [protect the token](https://www.rfc-editor.org/rfc/rfc6750#section-5.3) and message text with an encrypted connection such as a VPN. Keep the port off the public internet. Kirika leaves firewall rules unchanged.

## Build the client-only binary

If you already installed Kirika, skip the build and use `kirika` in place of `./target/client/release/kirika` below. Otherwise, run these commands from the project root on the Linux laptop.

```sh
cargo build --release --locked --no-default-features --target-dir target/client
./target/client/release/kirika --help
```

This builds the HTTP client commands, remote diagnostics and the `mcp` stdio adapter. It skips the HTTP server, inference worker and benchmarks. The laptop needs no CUDA, Vulkan, audio.cpp, model files or voice setup. With server playback it also needs no PipeWire. You can build on a compatible Linux machine and copy just `target/client/release/kirika`.

The default Cargo feature `server` enables the full desktop build. Using a separate target directory keeps the laptop binary alongside `target/release/kirika`. **Client-only `speak` always sends over HTTP.** Use `speak --http` in scripts that run with either build.

## Configure the laptop

Copy the desktop's private token once. Skip this step if you already have the file. Replace `user@desktop` with your SSH destination. This example assumes the default desktop token location and keeps your laptop's local token separate.

```sh
token_file="${XDG_CONFIG_HOME:-$HOME/.config}/kirika/desktop.token"
mkdir -p "$(dirname "$token_file")"
(umask 077 && scp user@desktop:.config/kirika/token "$token_file")
chmod 600 "$token_file"
```

Save the address and token file path on the laptop. For a direct connection over a VPN, replace `127.0.0.1:9876` with the desktop’s private address and port, for example `192.168.1.50:8765`.

```sh
./target/client/release/kirika config --server 127.0.0.1:9876 \
  --playback client \
  --token-file "${XDG_CONFIG_HOME:-$HOME/.config}/kirika/desktop.token"
```

New terminals and MCP sessions now use the saved settings automatically. If you previously exported overrides, remove them from your shell startup files and run `unset KIRIKA_SERVER KIRIKA_TOKEN_FILE KIRIKA_PLAYBACK` in the current shell.

```sh
./target/client/release/kirika config
./target/client/release/kirika status
./target/client/release/kirika speak --event-id laptop-build-42 'The laptop build finished.'
```

Use `./target/client/release/kirika status JOB_ID` with the returned ID. For a single command, supply the settings directly.

```sh
./target/client/release/kirika speak --http --server desktop.local:8765 'ビルドが完了しました。'
```

## Choose where to listen

Upgrade both binaries and restart the server before enabling streaming. With the server address and token already configured, run these commands on the laptop.

```sh
./target/client/release/kirika config --playback client
./target/client/release/kirika speak --http 'This should play on the laptop.'
```

| `--playback` | Where sound plays | When a new `speak` call returns |
| --- | --- | --- |
| `server` (default) | Machine running `kirika serve` | When the server accepts the job |
| `client` | Machine running `kirika mcp` or the HTTP CLI | After the local player finishes |
| `both` | Both machines, from one synthesis | After both players finish |

For one session, run `kirika mcp --playback client`. For one notification, use `kirika speak --http --playback both 'Ready.'`. The CLI and adapter stream 24 kHz mono PCM to `pw-play` as speech is generated. The MCP tool result contains JSON only. Local playback requires no audio support in the agent. Allow enough time for queued jobs and speech to finish when setting MCP timeouts. The CLI and adapter allow up to one hour for a streaming HTTP request, including time in the queue.

**The adapter's location matters.** If your IDE runs the agent and adapter on a remote SSH host, `client` plays there. Run the adapter on the computer with your speakers. If the remote agent can SSH back to that computer, its stdio command can be `ssh -T user@laptop /absolute/path/to/kirika mcp --playback client`. The laptop needs the saved server settings and access to its PipeWire session.

For a server without PipeWire, start `kirika serve --headless` on the synthesis machine. It keeps the same bind and authentication settings, skips all server audio checks, and reports `"audio":"disabled"` in `status`. Use `client` playback or silent WAV export. Requests for `server` or `both` return `503`. Ordinary servers also accept client playback during a server audio outage if synthesis is ready.

## Register the laptop's MCP adapter

For a source build, run the appropriate command from the project root. For an installed client, use the [installed binary’s absolute path](agents.md). If your current registration passes `--server` or `--token-file`, [remove the old registration](agents.md#connect-codex-and-claude-code) and register again without those overrides.

```sh
codex mcp add kirika -- "$PWD/target/client/release/kirika" mcp

claude mcp add --transport stdio kirika -- "$PWD/target/client/release/kirika" mcp
```

Restart the adapter or open a new agent session after changing the address, token path or playback setting. Both tools read these settings at startup. The adapter reads the token file on every call, so replacing the token at the same path takes effect immediately. Keep the token value out of prompts and command arguments.

## Client settings

Both builds store client settings in `$XDG_CONFIG_HOME/kirika/client.json` (normally `~/.config/kirika/client.json`). The file can contain the address, absolute token path and playback destination. Relative paths passed to `kirika config --token-file` are resolved from the current working directory. You can configure the client while the desktop is offline.

- `kirika config` prints the saved settings, or `{}` if none are saved.
- `kirika config --server desktop.local:8765` updates just the address. Supplying only `--token-file` updates just the path.
- `kirika config --reset` removes the saved settings and leaves the token and desktop configuration intact.

For each setting, the first available value wins, reading left to right. Only `config` writes these settings.

| Command flag | Environment variable | Saved JSON key | Default |
| --- | --- | --- | --- |
| `--server` | `KIRIKA_SERVER` | `server` | `127.0.0.1:8765` |
| `--token-file` | `KIRIKA_TOKEN_FILE` | `token_file` | `$XDG_CONFIG_HOME/kirika/token` or `~/.config/kirika/token` |
| `--playback` | `KIRIKA_PLAYBACK` | `playback` | `server` |

A bare hostname or IP uses HTTP on port 8765. A URL such as `http://desktop.local:8765` or `https://kirika.example.org` uses standard HTTP or HTTPS ports when the port is omitted. Save a custom port as part of `--server`. An explicit `--port` on a client request temporarily overrides it. Supply only the server address, without credentials, a path, query or fragment. HTTPS requires a TLS proxy in front of Kirika with a certificate trusted by the laptop. Clients skip HTTP proxies and redirects.

These settings apply to HTTP commands in both builds, including queue controls, remote diagnostics, speech and the MCP adapter. Full builds keep plain `speak` local.
