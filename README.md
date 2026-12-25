# Kirika

Kirika reads notifications aloud on Linux using text to speach engines. Hear when your tests pass or when [Codex or Claude Code](docs/agents.md) needs your input.

```sh
cargo test && kirika notify 'All tests passed.'
```

Speech runs locally. One [audio.cpp](https://github.com/0xShug0/audio.cpp) worker stays ready between messages and streams audio to PipeWire. You can listen on the server, [on another computer](docs/remote.md), or on both.

## Quick start

With Rust and a C compiler installed, build Kirika from the repository root. Then [try the simulator](#try-it-silently) or [set up desktop speech](#hear-your-first-notification).

```sh
cargo build --release --locked
```

### Try it silently

Run the simulator to test the CLI without downloading a model or setting up audio.

```sh
./target/release/kirika serve simulate
```

Open a second terminal in the same directory and send a test message.

```sh
./target/release/kirika status
./target/release/kirika notify --wait 'The build finished.'
```

Look for `simulated` on the **Mode** line and `"state":"played"` in the notification result. The simulator makes no sound. Press **Ctrl+C** in the first terminal before starting desktop setup.

### Hear your first notification

On Linux x86-64, install the PipeWire tools, WirePlumber, curl, GNU tar and gzip. For English with Kokoro, install the eSpeak NG runtime and language data too. See the [installation guide](docs/setup.md) for other platforms, languages and release builds.

```sh
./target/release/kirika setup
```

Choose **Desktop** and select your languages. Setup recommends a model for your hardware, downloads it and tests it silently.

Already have a worker and GGUF? Use [`setup local --configure-only` or `setup headless --configure-only`](docs/setup.md#configure-existing-files) to validate and save settings without installing anything.

| Model                                                                       | Best for                                                                                                       | Download                        |
| --------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------- | ------------------------------- |
| [Kokoro 82M](https://huggingface.co/hexgrad/Kokoro-82M)                     | CPU or smaller GPU, up to 54 built-in voices                                                                   | 190 MB, or 933 MB with Japanese |
| [Qwen3-TTS 0.6B Base](https://huggingface.co/Qwen/Qwen3-TTS-12Hz-0.6B-Base) | [Clone a recorded voice](docs/voices.md#use-a-reference-with-qwen3-tts) on CPU, including English and Japanese | 1.99 GB                         |
| [Higgs Audio v3 4B](https://huggingface.co/bosonai/higgs-tts-3-4b)          | Multilingual speech, expressive delivery and custom voices on a larger GPU                                     | 5.1 GB                          |

Setup installs `kirika` in `~/.local/bin` by default. Add that directory to your `PATH` if needed. For [Codex or Claude Code](docs/agents.md), choose MCP registration during setup to also install the `kirika-mcp` skill. Ask for speech explicitly, for example “Announce the test result aloud.” The first local tool call starts a shared background service. After 15 idle minutes, it releases the model and reloads it for the next speech request. No systemd or administrator access is needed for this mode.

For a CLI-only test, start the server in a terminal if it isn’t already running.

```sh
kirika serve
```

In another terminal, check for `"ready":true` and `"mode":"live"`, then send a message.

```sh
kirika status
kirika notify --wait 'Your build is ready.'
```

**Use `notify` while the server is running.** In the desktop build, plain `kirika speak` starts its own worker and requires the server to be stopped.

## Everyday commands

Use `kirika COMMAND --help` for options specific to a command, including nested commands such as `kirika voices import --help`. On desktop, `kirika voices list` reads local configuration unless you specify HTTP connection settings. Use `--local` to ignore saved or environment settings and `--remote` to query the running service. The client-only build always queries the service. Use `kirika notify` for HTTP speech in both builds. In the client-only build, `speak` is an alias for `notify`.

For help with one mode, use `kirika setup client --help`, `kirika doctor remote --help` or `kirika serve simulate --help`. Put options after the complete command name. Existing scripts using `speak --http`, `serve --simulate`, `setup --client`, `setup --headless`, `doctor --local-only` and `doctor --remote-only` continue to work.

| Task                                                                                                         | Command                                                          |
| ------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------- |
| List available voices                                                                                        | `kirika voices list`                                             |
| List local models and voice counts                                                                           | `kirika models list`                                             |
| [Generate a synthetic reference](docs/voices.md#add-a-named-voice) with Higgs, with the service stopped      | `kirika voices create narrator --designer higgs --seed 77`       |
| [Add Qwen built-in voices](docs/voices.md#use-several-models-together) after setup, with the service stopped | `kirika models add custom --download qwen-custom-0.6b`           |
| Choose a registered voice for one message                                                                    | `kirika notify --voice vivian 'Build complete.'`                 |
| See active and waiting jobs                                                                                  | `kirika queue`                                                   |
| Check or cancel one job                                                                                      | `kirika status JOB_ID` or `kirika cancel JOB_ID`                 |
| Stop all speech and clear the queue                                                                          | `kirika stop`                                                    |
| Shut down the on-demand HTTP service                                                                         | `kirika shutdown`                                                |
| Mute for 30 minutes or resume early                                                                          | `kirika mute --for 30m` or `kirika unmute`                       |
| Save a WAV silently                                                                                          | `kirika notify --output build.wav 'Build complete.'`             |
| Diagnose a problem                                                                                           | `kirika doctor`, `kirika doctor local` or `kirika doctor remote` |

By default, server playback returns a job ID as soon as the message joins the queue. Add `--wait` when a script needs to know whether playback succeeded.

### Terminal and script output

`models list`, `models inspect`, `voices list`, `voices inspect`, `status`, `queue`, `paths` and `doctor` show readable text in a terminal. Piping or redirecting stdout produces one line of JSON. Use `--json` for indented JSON or `--plain` to keep the terminal layout in a file or pager.

```sh
kirika models list
kirika voices list | jq -r '.voices[]'
kirika status --json
kirika queue --plain | less
```

If a script reads the text from `paths`, `doctor` or `voices inspect`, add `--plain` or switch to parsing JSON. HTTP and MCP responses keep their existing formats.

## Guides

- [Install and maintain Kirika](docs/setup.md) — models, languages, storage and removal
- [Customize notifications](docs/notifications.md) — priorities, voices, pronunciation and quiet hours
- [Create a voice](docs/voices.md) — recordings, [prompt-based design](docs/voices.md#design-a-voice), [emotional references](docs/voices.md#fill-missing-expressions) and [full Qwen fine-tuning on CPU or CUDA](docs/voices.md#full-supervised-fine-tuning)
- [Listen on a laptop](docs/remote.md) — client setup, SSH and headless servers
- [Connect Codex or Claude Code](docs/agents.md) — MCP registration and the voice notification skill
- [Use the HTTP API](docs/http.md) — curl examples, endpoints, streaming and safe retries

## Development checks

Run `cargo test --locked` and `cargo test --locked --no-default-features` for the desktop and client builds. See [development and benchmarks](docs/development.md) for formatting, Clippy and the prerequisites for each optional test.
