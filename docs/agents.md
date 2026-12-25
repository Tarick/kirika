# Connect Codex and Claude Code

Run `kirika setup --codex` or `kirika setup --claude` to register the adapter and install the **kirika-mcp** skill. Use both flags for both agents. Add `--client` on a [laptop using a remote server](remote.md). For a local desktop, choose **on demand** for the default startup behavior.

## Request a voice notification

Open a new agent session and ask “Run the tests and announce the result aloud.” The skill instructs the agent to speak once when the tests finish. “Run the tests and let me know” gets a chat reply only. You can also ask for specific events, such as “For this task, give me a voice notification whenever you need my input.”

The skill uses the configured voice unless you request another. It leaves ordinary progress updates silent. Remove any older instructions in `AGENTS.md` or `CLAUDE.md` that ask for automatic announcements. Kirika leaves those files untouched.

| Agent | User skill installed by setup |
| --- | --- |
| [Codex](https://developers.openai.com/codex/skills/) | `~/.agents/skills/kirika-mcp/SKILL.md` |
| [Claude Code](https://code.claude.com/docs/en/skills) | `~/.claude/skills/kirika-mcp/SKILL.md` |

Rerunning setup or running `kirika update` refreshes managed skills and adds the skill for agents registered by older Kirika installers. Existing user files and edited skills stay in place. If you registered manually, rerun setup with the matching flag and the same installation options, or copy the [bundled skill](../skills/kirika-mcp/SKILL.md) to the path above and maintain it yourself.

## Manual MCP registration

To register an existing installation manually, use the commands below. The examples use the default installation path. For a [remote desktop](remote.md#register-the-laptops-mcp-adapter), register the laptop binary instead.

**[Codex](https://developers.openai.com/codex/mcp/)**

```sh
codex mcp add kirika -- "$HOME/.local/bin/kirika" mcp
codex mcp get kirika
```

**[Claude Code](https://code.claude.com/docs/en/mcp)**

```sh
claude mcp add --transport stdio kirika -- "$HOME/.local/bin/kirika" mcp
claude mcp get kirika
```

Claude Code defaults to a private registration for the current project. For all your projects, add `--scope user` before `kirika` in the registration command. Open a new agent session after registering. To remove a registration, use `codex mcp remove kirika` or `claude mcp remove kirika` with the matching scope.

Each client launches its own `kirika mcp` process over stdin and stdout. Both adapters share the HTTP service's worker. With default settings, run the local service and agents as the same desktop user with the same XDG config directory. For a custom port, pass the same `--port 9000` to `serve`, `mcp`, `voices list`, `status` and `notify`.

## On-demand startup

On a configured desktop, the first local tool call starts the background HTTP service. Starting an agent or listing its tools leaves the model unloaded. Multiple sessions share the service, even after the original session closes.

Queue controls and voice listings work as soon as HTTP responds. Before submitting speech, the adapter waits up to 90 seconds for the selected playback destination, including when reconnecting during startup. Client playback can proceed while desktop audio is unavailable. The adapter retries readiness checks and submits each speech request once.

After **15 minutes without work** the service releases the model. HTTP stays available. The next speech request reloads the worker. Use `kirika shutdown` to stop the on-demand service before maintenance. A later MCP call can start it again. Use `kirika stop` to cancel speech while keeping the service running.

- To require manual startup, choose `kirika setup --startup manual` or register `kirika mcp --no-start` for one adapter.
- With [login startup](setup.md#optional-systemd-startup), the adapter can start the managed user unit if stopped. The unit keeps its configured idle behavior.
- A client-only installation or an explicit server address or token path disables automatic local startup. This includes saved settings, environment variables and SSH tunnels on loopback. Start the service on the synthesis machine.
- A local `--port` override works for native on-demand startup. The managed login unit uses the default port.

## Available tools

| Tool | Example arguments | Result |
| --- | --- | --- |
| `list_voices` | `{}` | Lists the server’s `voices` and `default_voice` without playing audio. |
| `voice_capabilities` | `{"voice":"reader"}` | Lists accepted delivery values for a voice. Both `voice` and `profile` are optional. Use `{}` for the server default. |
| `speak` | `{"text":"The build finished.","event_id":"build-43"}` | Only `text` is required. Returns a receipt. The optional `event_id` follows the [retry rules](http.md#retry-a-notification-safely). |
| `speech_status` | `{"id":"3e3a2b2d31f1ccd8-1"}` | Looks up the job using the server-assigned ID. |
| `speech_queue` | `{}` | Lists active and pending jobs, profiles and silence settings. |
| `cancel_speech` | `{"id":"3e3a2b2d31f1ccd8-1"}` | Cancels the specified job. |
| `stop_speech` | `{}` | Cancels active and pending jobs for all clients. |

MCP `speak` accepts the same speech fields as HTTP. Set `"wait":true` to wait for its terminal state.

Example `speak` arguments for a Higgs server with a voice named `kirika`

```json
{"voice":"kirika","emotion":"elation","sfx":"laughter","text":"All twelve tests passed!","event_id":"build-44-passed"}
```

## Ask for an emotion

Try “If the build fails, announce it angrily using the reader voice.” The agent checks `voice_capabilities` with `{"voice":"reader"}` before speaking. If `emotion.supported` includes `anger`, it can send

```json
{"voice":"reader","emotion":"anger","text":"The build failed.","event_id":"build-45-failed"}
```

These are the public names accepted by `speak`. Kirika selects the matching [recording or model instruction](voices.md#how-kirika-selects-a-reference). If the tone is unavailable, the bundled skill keeps the voice and uses normal delivery unless you required that tone. You can explicitly allow an alternative.

For recurring events, configure a [delivery profile](notifications.md#delivery-profiles-and-pronunciation) in `notifications.toml` on the server, then restart it. This example assumes `reader` supports `anger`.

```toml
[profiles.build_failed]
voice = "reader"
emotion = "anger"
volume = 25
```

Ask the agent to use `build_failed` when a build fails. The agent checks `voice_capabilities` with `{"profile":"build_failed"}` and any voice override. A false `profile.compatible` means the inherited settings would fail. Omitting an emotion still inherits the profile's emotion. [Capability lookups](http.md#check-voice-capabilities) are silent, while an unsupported `speak` request can queue a spoken error.

## Troubleshooting

For `service_start_failed`, check `kirika status` and `service.log` under the logs directory shown by `kirika paths`. For a managed unit, use `journalctl --user -u kirika.service`. For `service_unreachable` or `credential_unavailable`, check the server, port and token file. The adapter reconnects on the next call. After upgrading, restart the server and open a new agent session to load the new tool definitions.
