# Connect Codex and Claude Code

To set up a local desktop and register the adapter in one step, run `kirika setup --codex` or `kirika setup --claude`. Choose **on demand** for the default startup behavior. If you already registered during [setup](setup.md), open a new agent session and try `list_voices`.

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

Each client launches its own `kirika mcp` process over stdin and stdout. Both adapters share the HTTP service's worker. With default settings, run the local service and agents as the same desktop user with the same XDG config directory. For a custom port, pass the same `--port 9000` to `serve`, `mcp`, `list-voices`, `status` and `speak --http`.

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
| `speak` | `{"text":"The build finished.","event_id":"build-43"}` | Only `text` is required. Returns a receipt. The optional `event_id` follows the [retry rules](http.md#retry-a-notification-safely). |
| `speech_status` | `{"id":"3e3a2b2d31f1ccd8-1"}` | Looks up the job using the server-assigned ID. |
| `speech_queue` | `{}` | Lists active and pending jobs, profiles and silence settings. |
| `cancel_speech` | `{"id":"3e3a2b2d31f1ccd8-1"}` | Cancels the specified job. |
| `stop_speech` | `{}` | Cancels active and pending jobs for all clients. |

MCP `speak` accepts the same speech fields as HTTP. Set `"wait":true` to wait for its terminal state.

## Example instructions for AI agents

Paste this into `AGENTS.md` for Codex or `CLAUDE.md` for Claude Code. Replace `kirika` with your preferred voice.

> Before the first spoken update in a session, call Kirika’s `list_voices` with `{}`. Use `kirika` if listed, otherwise use the returned `default_voice`. Pass the chosen name in `voice`.
>
> Call `speak` once when a requested build finishes or you need my input. Write one short sentence in the conversation language. Keep secrets, raw logs, paths and control tags out of `text`.
>
> If the server uses Higgs, give successful builds an `emotion` of `elation`. Use `relief` after fixing a stubborn failure. For Kokoro or an unknown model, omit emotion, effects, style, speed and pitch.
>
> Give each event a fresh `event_id`. Reuse it only when retrying the exact same arguments. If a response includes an `id`, use `speech_status` to check playback. Report any failure in chat.

Example `speak` arguments for a Higgs server with a voice named `kirika`

```json
{"voice":"kirika","emotion":"elation","sfx":"laughter","text":"All twelve tests passed!","event_id":"build-44-passed"}
```

## Troubleshooting

For `service_start_failed`, check `kirika status` and `service.log` under the logs directory shown by `kirika paths`. For a managed unit, use `journalctl --user -u kirika.service`. For `service_unreachable` or `credential_unavailable`, check the server, port and token file. The adapter reconnects on the next call. After upgrading, restart the server and open a new agent session to load the new tool definitions.
