# Kirika

Kirika turns text notifications into speech on a Linux desktop. A build script can post “All twelve tests passed.” over HTTP, or Codex and Claude Code can call the `speak` tool when they need your attention. Sound plays on the machine running `kirika serve` by default. [Choose where to listen](#choose-where-to-listen) to hear speech on your laptop or on both machines.

Kirika is written in Rust and keeps one local audio.cpp worker warm. Choose **Kokoro 82M** for lightweight CPU or GPU speech with up to 54 built-in voices, or **Higgs Audio v3 4B** for [multilingual speech](https://huggingface.co/bosonai/higgs-tts-3-4b#supported-languages), [expressive delivery](#voices-and-delivery) and [voice cloning](#import-recordings). Speech streams to PipeWire. No training or cloud speech API is required.

```text
Codex / Claude Code ── kirika mcp ──────┐
Scripts / curl / kirika speak --http ───┴─ HTTP ─→ kirika serve ─→ audio.cpp ─→ PipeWire
                                                     one queue     one worker
```

[Try it silently](#try-it-without-a-gpu) · [Build the laptop client](#build-the-client-only-binary) · [Install on Linux](#install-on-linux) · [Run the server](#run-the-http-service) · [HTTP API](#send-http-json-directly) · [Connect agents](#connect-codex-and-claude-code) · [Start at login](#optional-systemd-startup)

## Install on Linux

Run setup as the user who will run Kirika. Choose **Desktop** for local speech, **Headless** for a server without speakers, or **Client** to connect to another machine. A client needs no GPU, workers or model weights.

From a checkout, run the wizard with Rust and a C compiler installed.

```sh
cargo run --release --locked -- setup
```

### Install a GitHub release

Once the first Linux release is published on [GitHub Releases](https://github.com/Tarick/kirika/releases), the following command downloads a prebuilt binary and launches the same wizard. It needs Bash, curl, awk and GNU coreutils. You can [inspect the installer](install.sh) first. It compares the binary with the SHA-256 checksum in the same release.

```sh
curl -fsSL https://raw.githubusercontent.com/Tarick/kirika/main/install.sh | bash
```

For the smaller client build, use the following command.

```sh
curl -fsSL https://raw.githubusercontent.com/Tarick/kirika/main/install.sh | bash -s -- --client
```

The release workflow targets Linux x86-64 for desktop and client builds, plus ARM64 for the client. It builds on Ubuntu 24.04. Use a compatible glibc system with Linux 5.6 or newer for installation management. Set `KIRIKA_VERSION` on the Bash side of the pipe to select a release tag. For a manual download, verify the asset against `SHA256SUMS`, make it executable and run it with `setup` from outside the destination directory.

### First run

- **Desktop** needs a [CPU or supported GPU](#choose-a-model-and-hardware), curl, GNU tar, gzip, PipeWire utilities and WirePlumber. The CUDA installer also uses `dpkg-deb` to extract NVIDIA libraries locally. Automatic worker downloads target Linux x86-64. Use `--engine /path/to/audiocpp_server` for an existing worker.
- **Headless** skips desktop audio checks. Choose [client playback](#choose-where-to-listen). The service listens on loopback until you explicitly [configure network access](#listen-on-all-ipv4-interfaces).
- **Client** needs the [server address and a private token file](#configure-the-laptop). Install `pw-play` to play on the client.

Setup [recommends a model and hardware](#choose-a-model-and-hardware) and checks the worker before downloading weights. Allow additional space for workers, temporary archives and optional voice analysis tools. Review the [Kokoro model card](https://huggingface.co/hexgrad/Kokoro-82M) or [Higgs license](https://huggingface.co/bosonai/higgs-tts-3-4b/blob/main/LICENSE) before downloading. Rerun the same command to resume interrupted downloads.

The default executable is `~/.local/bin/kirika`. Add `~/.local/bin` to your `PATH` if necessary. The examples below use `kirika` for the installed binary. In the source examples further down, substitute it for `./target/release/kirika`.

If you skipped automatic startup, run `kirika serve` on the desktop or `kirika serve --headless` on a headless machine. From another terminal on a desktop, try

```sh
kirika status
kirika speak --http "Installation completed."
```

### Choose a model and hardware

Choose the [languages](#choose-speech-languages) you want during setup. For languages supported by both models, fresh installations use the hardware recommendations below. Choose `model`, `hardware`, `languages` or `voices` to adjust the recommendation. Choose `detect` to clear previous choices and recompute both. Enter keeps the displayed choices. Setup tests speech silently before saving the configuration.

| Hardware | Default model | Default execution |
| --- | --- | --- |
| One selected dedicated GPU with at least 8 GiB total and 6 GiB free | Higgs Q8 (5.1 GB) | GPU |
| Smaller GPU, shared or unknown memory, or no detected GPU | Kokoro Q8 (190 MB, or 933 MB with Japanese) | CPU |
| Explicit CPU request on a fresh installation | Kokoro Q8 | CPU |
| Explicit GPU request below the Higgs budget | Kokoro Q8 | GPU |

For a 4 GB laptop, try the first command. Each line below is a separate setup choice.

```sh
kirika setup --model-family kokoro --backend cpu
kirika setup --model-family kokoro --backend gpu
kirika setup --model-family higgs --backend cuda
kirika setup --model-family higgs --backend vulkan
kirika setup --model-family auto --backend auto --device auto --yes
```

- **CPU** uses system RAM. Kokoro uses the portable worker and needs eSpeak NG language data for English and several other languages. See the [audio.cpp language requirements](https://github.com/0xShug0/audio.cpp/blob/main/docs/models/kokoro_tts.md#runtime-resources). On an i5-10400F a short English notification took about 1.1 seconds with Kokoro. Explicit `--model-family higgs --backend cpu` works but needs several GiB of RAM and can take minutes to initialize. A two-second clip took about 24 seconds to generate on that CPU.
- **GPU** requires a physical GPU. `gpu` tries CUDA and then Vulkan. Use `cuda` or `vulkan` to require one API. See [device selection](#choose-the-gpu) for multiple cards.
- **Automatic** picks the model during setup. At runtime `--backend auto` uses the GPU for Higgs and the CPU for Kokoro unless a GPU device is selected. A startup failure never triggers a second model download. CPU and GPU are separate modes without partial offloading.
- **Switching** retains previous settings for omitted choices, including the model on older Higgs installations. Specify both flags to change both. Setup keeps previously downloaded models and Higgs recordings. For an external GGUF pass `--model /path/to/file.gguf` when switching back. Recent audio.cpp GGUFs identify their family. For ambiguous files supply `--model-family` as well.
- **Verification** is available through `kirika paths --json`, `kirika doctor --local-only` and, while serving, `kirika status`. Live status includes `model_family`, `requested_backend`, `backend`, `device` and `default_voice`. Model selection lives on the server. HTTP and MCP clients use its active model.

### Choose speech languages

Enter language codes separated by commas, with the default first. For English and Japanese on a CPU, use the wizard or run

```sh
kirika setup --model-family kokoro --backend cpu --languages en,ja
```

To **add Japanese** to an existing installation, run `kirika setup --add-language ja` on the server. Stop a manually started server first. Setup keeps the existing hardware and default voice. To choose a different Japanese voice, add `--language-voice ja=jm_kumo`. Setup silently tests the selected languages before saving.

- **Kokoro Compact** (190 MB) supports US and British English (`en-US`, `en-GB`), Spanish (`es`), French (`fr`), Hindi (`hi`), Italian (`it`), Brazilian Portuguese (`pt-BR`) and Mandarin (`zh`). Install the eSpeak NG runtime and language data for English diagnostics and other languages. Ubuntu packages are `libespeak-ng1` and `espeak-ng-data`.
- **Kokoro Multilingual** (933 MB) adds the UniDic dictionary for Japanese (`ja`). Setup selects this file when you request Japanese and keeps any existing compact file. If you supply `--model` yourself, use the [multilingual GGUF](https://huggingface.co/audio-cpp/audio.cpp-gguf/tree/main/Kokoro-82M-GGUF). On Linux x86-64, setup uses `dpkg-deb` to extract a private copy of MeCab when needed. You can also install `libmecab2` or set `AUDIOCPP_MECAB_LIBRARY` to the absolute library path.
- **Higgs** detects languages directly. Setup also has test sentences for German (`de`), Korean (`ko`), Polish (`pl`), Russian (`ru`) and Ukrainian (`uk`). The [full language list](https://huggingface.co/bosonai/higgs-tts-3-4b#supported-languages) is broader.

Kokoro chooses one voice per request. Kana identifies Japanese. For Han characters alone, Kirika favors Mandarin unless Japanese is the default or Japanese is selected without Mandarin. For Latin text, Kirika chooses among configured languages and falls back to the default for uncertain results. Use `--language` to resolve ambiguity. A voice supplied directly or through a profile takes precedence.

```sh
kirika speak 'All tests passed.'
kirika speak 'テストが完了しました。'
kirika speak --language ja '先生'
kirika speak --voice jm_kumo 'おはようございます。'
```

### Storage and unattended setup

Pass setup options to the release installer after `bash -s --`, or to the executable as shown below. These examples are separate installation choices.

```sh
kirika setup --models-dir /mnt/data/AI/models
kirika setup --model /mnt/data/AI/models/higgs-audio-v3-tts-4b-q8_0.gguf
kirika setup --home /mnt/data/kirika-app --models-dir /mnt/data/AI/models
kirika setup --home /mnt/data/kirika-app --portable
kirika setup --client --server desktop:8765 --token-file "$HOME/desktop.token" --yes
kirika setup --headless --backend vulkan --yes
```

Use `--yes` to accept setup defaults and required downloads without prompts. Opt in to `--with-import` for [recording analysis](#import-recordings), `--systemd` for startup at login, and `--codex` or `--claude` for MCP registration. The installer leaves existing unrelated executables, shortcuts and registrations in place. Install missing system packages separately.

| Choice | Storage behavior |
| --- | --- |
| Default | Uses [XDG directories](#voice-persistence-and-recovery). Workers and models live under `~/.local/share/kirika/`. |
| `--models-dir DIR` | Store GGUF weights separately. A pre-existing custom directory is treated as shared. |
| `--model FILE` | Read an existing GGUF in place. Kirika leaves the original file alone. |
| `--home DIR` | Keep the executable, configuration, voices, engines, import tools, models, logs, cache and state under one private directory. Use a dedicated location outside the checkout. |
| `--portable --home DIR` | Also skip the command shortcut, systemd and MCP registrations. Run `DIR/bin/kirika` directly. Temporary worker sockets still use the OS runtime directory. |

The installed executable discovers its custom home when invoked through a shortcut or agent. Explicit flags take priority over `KIRIKA_HOME`, `KIRIKA_MODEL` and `KIRIKA_MODELS_DIR`, followed by saved settings and defaults. Use absolute paths in environment variables. Run `kirika paths` or `kirika paths --json` to check the effective locations. Use real directories without symlink components for managed paths.

### Maintenance and removal

```sh
kirika repair
kirika update
kirika setup --move-models /mnt/new-disk/models
kirika setup --move-home /mnt/new-disk/kirika-app
```

Repair verifies the installation and restores missing downloadable components. Update uses the release installer, so it requires a published release. Stop any manually started server before maintenance. Migration copies and verifies managed files before removing originals. Choose a new directory for a home move. Shared or external models stay in place. Keep backups of personal recordings and independently maintained configuration. After moving, run the new executable and update any shell overrides or manually configured launchers.

Preview the exact file list first. Use one of the removal commands that follows.

```sh
kirika uninstall --dry-run
kirika uninstall
kirika uninstall --remove-models
kirika uninstall --purge
```

- **Default removal** removes the installed executable, workers, import tools, managed cache, partial downloads and installer-created integrations. It keeps weights, settings, credentials, logs and voices for reinstall.
- **`--remove-models`** also removes weights downloaded into private storage.
- **`--purge`** additionally removes tracked personal files. Voice references require a second confirmation. For unattended purge with voices use `--purge --yes --confirm-voices`. Add `--dry-run` to preview any mode.

Kirika uses a private `installation.json` in its state directory to track ownership. It leaves unrelated files, shared models, original recordings, system packages and changed files in place. Missing or invalid records block automatic removal. Keep the record if you plan to reinstall or remove retained files later. After default removal, use a fresh binary with the same `--home` or XDG settings to run another removal command.


## Try it without a GPU

For real CPU speech, use [Kokoro setup](#choose-a-model-and-hardware). For a silent test, build the CLI and start the simulator. It exercises authentication, queueing and job status without downloading weights or playing sound.

```sh
cargo build --release --locked
./target/release/kirika serve --simulate
```

In a second terminal in the project root, check readiness and send a notification.

```sh
./target/release/kirika status
./target/release/kirika list-voices
./target/release/kirika speak --http --voice kirika --emotion elation --event-id demo-1 'All twelve tests passed.'
```

The simulator offers two sample names, `test` (the default) and `kirika`, without reading any recordings. The server returns a receipt immediately. Your job ID will differ.

```json
{"id":"3e3a2b2d31f1ccd8-1","mode":"simulated","replayed":false,"state":"queued"}
```

Check the job with `./target/release/kirika status 3e3a2b2d31f1ccd8-1`, replacing the example ID with the `id` from your receipt. After about half a second, the simulated job reaches `played`. Repeat the same `speak` command to see `"replayed":true` and the original job ID. Press Ctrl+C in the server terminal before switching to live speech.

## Run the HTTP service

Complete [setup](#install-on-linux) or [manual installation](#reproduce-the-installation) once. Start the server as the desktop user who owns the PipeWire session. For a server without an audio device, use [`serve --headless`](#choose-where-to-listen).

```sh
./target/release/kirika serve
```

In a second terminal, run `./target/release/kirika status`. Wait for `"ready":true` and check that `mode` is `live`. The server warms up the model, checks the spoken error cache and tests the audio output silently. The readiness response includes a separate availability flag for each playback destination.

Kokoro [selects a voice by language](#choose-speech-languages). The examples below use Higgs, which supports mixing languages. For either model, `--language` also selects optional [pronunciation rules](#delivery-profiles-and-pronunciation).

```sh
./target/release/kirika speak --http 'The build finished.'
./target/release/kirika speak --http 'Збірку завершено.'
./target/release/kirika speak --http 'テストが12件すべて成功しました。'
./target/release/kirika speak --http 'API のビルドが完了しました。'
```

**Use `speak --http` while the service is running.** In the full desktop build, plain [`speak`](#run-standalone-speech) loads its own worker and requires the server to be stopped. Kirika holds a per-user lock to prevent a second worker from competing for memory.

The server handles one job at a time and starts playing as soon as the first audio is ready. By default, 16 more jobs can wait. Set the limit with `serve --queue-capacity 32`. Ctrl+C or SIGTERM stops playback and clears pending jobs, history and retry keys.

### Manage notifications

```sh
kirika speak --http --wait 'The release is ready.'
kirika speak --http --priority urgent --expires-in 60s --group build 'The build needs attention.'
kirika queue
kirika cancel JOB_ID
kirika stop
kirika mute --for 30m
kirika unmute
```

- `--wait` returns the terminal job state and exits unsuccessfully on failure, cancellation or expiry. Without it, server playback returns a receipt when the job is accepted.
- Urgent jobs go ahead of waiting normal jobs. The active job continues, and jobs at the same priority keep arrival order. `--expires-in` sets how long the job may wait before dispatch. Use seconds or the `s`, `m` or `h` suffix.
- A notification with the same `--group` and playback destination replaces a pending one. Group names use 1–64 ASCII letters, digits, underscores or hyphens and start with a letter or digit.
- `queue` shows the active job, pending jobs, positions and estimated wait without exposing message text. `cancel` uses the ID returned from submission. `stop` cancels active and pending jobs for all clients on this server.
- `mute` cancels audible notifications and blocks new ones, including urgent jobs. Omit `--for` to mute until `unmute` or a restart. Silent WAV exports are still available. `unmute` ends manual mute. [Quiet hours](#quiet-hours) still apply.

### Release worker memory between notifications

Start a live server with `kirika serve --idle-unload 15m` to stop the inference worker after 15 minutes without work. The server reports `"model":"idle"`, remains available for new requests, and reloads the model on demand. Run `kirika warmup` to reload it and wait for readiness. Without `--idle-unload`, the model stays resident.

### Listen on all IPv4 interfaces

The default address is `127.0.0.1:8765`. To accept requests from another machine, start the server with

```sh
./target/release/kirika serve --bind 0.0.0.0 --port 8765
```

On the other machine, use the desktop's actual hostname or IP address as the destination. The wildcard `0.0.0.0` is only a listening address. Binding a single LAN address excludes loopback. The `--bind` option (alias `--host`) also works with `--simulate`.

**HTTP is unencrypted.** Restrict the port to trusted clients and [protect the token](https://www.rfc-editor.org/rfc/rfc6750#section-5.3) and message text with an encrypted connection such as a VPN. Keep the port off the public internet. Kirika leaves firewall rules unchanged.

## Use a desktop server from a laptop

Run the [server on the desktop](#listen-on-all-ipv4-interfaces). The laptop needs a compatible Kirika client binary and a private copy of the desktop's token. For laptop playback, install PipeWire's `pw-play` on the laptop and run the client in your audio session.

### Build the client-only binary

From the project root on the Linux laptop, run

```sh
cargo build --release --locked --no-default-features --target-dir target/client
./target/client/release/kirika --help
```

This builds the HTTP client commands, remote diagnostics and the `mcp` stdio adapter. It skips the HTTP server, inference worker and benchmarks. The laptop needs no CUDA, Vulkan, audio.cpp, model files or voice setup. With server playback it also needs no PipeWire. You can build on a compatible Linux machine and copy just `target/client/release/kirika`.

The default Cargo feature `server` enables the full desktop build. Using a separate target directory keeps the laptop binary alongside `target/release/kirika`. **Client-only `speak` always sends over HTTP.** Use `speak --http` in scripts that run with either build.

### Configure the laptop

Copy the desktop's private token once. Skip this step if you already have the file. Replace `user@desktop` with your SSH destination. This example assumes the default desktop token location and keeps your laptop's local token separate.

```sh
token_file="${XDG_CONFIG_HOME:-$HOME/.config}/kirika/desktop.token"
mkdir -p "$(dirname "$token_file")"
(umask 077 && scp user@desktop:.config/kirika/token "$token_file")
chmod 600 "$token_file"
```

Save the address and token file path on the laptop. Replace `192.168.1.50` with the desktop's address on your protected network.

```sh
./target/client/release/kirika config --server 192.168.1.50:8765 \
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

### Choose where to listen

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

### Register the laptop's MCP adapter

Run the appropriate command from the project root. If your current registration passes `--server` or `--token-file`, [remove the old registration](#connect-codex-and-claude-code) and register again without those overrides.

```sh
codex mcp add kirika -- "$PWD/target/client/release/kirika" mcp

claude mcp add --transport stdio kirika -- "$PWD/target/client/release/kirika" mcp
```

Restart the adapter or open a new agent session after changing the address, token path or playback setting. Both tools read these settings at startup. The adapter reads the token file on every call, so replacing the token at the same path takes effect immediately. Keep the token value out of prompts and command arguments.

### Client settings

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

These settings apply to HTTP commands in both builds, including queue controls, remote diagnostics, speech and the MCP adapter. Full builds keep plain `speak` local. To use an SSH tunnel, keep the desktop server on loopback, run `ssh -N -L 9876:127.0.0.1:8765 user@desktop` in another terminal and save `127.0.0.1:9876` as the server address with the desktop token path.

## Voices and delivery

Run `./target/release/kirika list-voices` against the running server. **Kokoro** defaults to `af_heart`. Its response includes `languages` (voice IDs to language codes), `language_voices` (configured defaults) and `unavailable` when presets lack resources. Check a single preset locally with `kirika inspect-voice jf_alpha --json`. Use `kirika speak --http --voice af_bella "Tests passed."` or `kirika speak --http --voice jf_alpha "テストが完了しました。"`. Stop the service before changing the persisted default with `kirika init --voice af_bella`.

Kokoro accepts volume, pronunciation and queue settings. Kirika rejects emotion, sound effects, style, pitch and speed for Kokoro, including settings inherited from profiles. Reference imports and recording previews apply to Higgs.

**Higgs** starts with `test`. After [adding a second voice](#add-a-named-voice), the response might look like this.

```json
{"default_voice":"test","voices":["kirika","test"]}
```

Use the names exactly as listed. The same optional settings work with MCP `speak`, HTTP `POST /v1/speak` and the corresponding `speak` flags in both CLI builds. Explicit settings take precedence over [profile settings](#delivery-profiles-and-pronunciation). The server uses its default voice when neither the request nor the profile selects one.

```sh
./target/release/kirika speak --http --voice kirika --emotion elation --sfx laughter 'All tests passed!'
./target/release/kirika speak --http --voice test --style whispering --speed slow --pitch low 'One more thing.'
```

| Field | Accepted values |
| --- | --- |
| `voice` | One name from `list_voices` or `kirika list-voices` |
| `emotion` | `elation`, `amusement`, `enthusiasm`, `determination`, `pride`, `contentment`, `affection`, `relief`, `contemplation`, `confusion`, `surprise`, `awe`, `longing`, `arousal`, `anger`, `fear`, `disgust`, `bitterness`, `sadness`, `shame`, `helplessness` |
| `sfx` | `cough`, `laughter`, `crying`, `screaming`, `burping`, `humming`, `sigh`, `sniff`, `sneeze` |
| `style` | `singing`, `shouting`, `whispering` |
| `speed` | `very_slow`, `slow`, `fast`, `very_fast` |
| `pitch` | `low`, `high` |
| `volume` | Integer percent from 0 to 200. Default 100. |
| `profile` | Configured profile name |
| `language` | Kokoro voice selection and pronunciation dictionary tag such as `ja` or `en-US` |
| `priority` | `normal` (default), `urgent` |
| `expires_in` | Integer seconds from 1 to 31,536,000 in HTTP and MCP. CLI flag `--expires-in`. |
| `group` | Identifier for replacing a pending notification at the same destination |

Keep `text` plain. Kirika generates the [Higgs control tags](https://huggingface.co/bosonai/higgs-tts-3-4b/blob/main/PROMPTING.md) internally and rejects raw tags. `sfx` adds a single vocal cue at the start, including the matching sound word, so leave “Haha” or “Ahem” out of the text. For a long notification, Kirika repeats the delivery settings on each segment and adds the cue only to the first. These settings guide synthesis. Their strength varies by voice and wording.

### Delivery profiles and pronunciation

Create `${XDG_CONFIG_HOME:-$HOME/.config}/kirika/notifications.toml` on the machine running the desktop worker. The file is optional. Restart the server after editing it. Standalone speech also reads the file.

```toml
volume = 90

[profiles.success]
voice = "test"
emotion = "elation"
volume = 80

[profiles.needs_input]
emotion = "concern"
speed = "slow"

[pronunciation]
"API" = "A P I"
"C++" = "see plus plus"

[languages.en.pronunciation]
"API" = "ay pee eye"

[quiet_hours]
start = "22:00"
end = "07:00"
```

```sh
kirika speak --http --profile success --language en --volume 70 'The API build passed.'
```

Profiles can set `voice`, `emotion`, `sfx`, `style`, `speed`, `pitch` and `volume`. The profile-only value `concern` maps to `contemplation`. Volume comes from the request, the profile, the top-level setting or 100, in that order. `kirika queue` and `kirika status` report the configured profile names.

Pronunciation replacements match whole, case-sensitive tokens, including terms like `C++`. The requested language tag matches its table case-insensitively. For the same token, the language table takes precedence over the global one. With no matching language table, only global rules apply.

### Quiet hours

`[quiet_hours]` uses the server’s local clock, with an inclusive start and exclusive end. Times use 24-hour `HH:MM` and can cross midnight. During the interval, the server suppresses normal notifications. Urgent notifications and silent WAV exports can proceed. Manual mute still silences urgent notifications.

### Export a WAV without playback

```sh
kirika speak --http --output build.wav 'The build passed.'
```

Both CLI builds can save a 24 kHz mono WAV from the server without playing it. Use a new filename. Kirika publishes the file only after a successful stream. The export works with a headless or muted server and requires no local PipeWire. An idempotent retry returns the previous job without resending its audio. The CLI reports `audio_not_replayed` and leaves the destination untouched.

## Send HTTP JSON directly

Every endpoint requires `Authorization: Bearer <token>`. The first `init` or `serve` creates a private token file, which the CLI and MCP adapter read automatically. The following example uses curl and `jq`. It passes the authorization header through stdin, submits one job and looks up its state.

```sh
kirika_url=http://127.0.0.1:8765
token_file="${XDG_CONFIG_HOME:-$HOME/.config}/kirika/token"

kirika_http() {
  printf 'Authorization: Bearer %s\n' "$(cat "$token_file")" |
    curl --noproxy '*' -sS -H @- "$@"
}

kirika_http "$kirika_url/ready" | jq .
kirika_http "$kirika_url/v1/voices" | jq .
receipt=$(kirika_http "$kirika_url/v1/speak" \
  -H 'Content-Type: application/json' \
  -H 'Idempotency-Key: build-42-complete' \
  --data '{"text":"ビルドが完了しました。","emotion":"relief"}')
printf '%s\n' "$receipt"
job_id=$(printf '%s\n' "$receipt" | jq -er '.id') &&
  kirika_http "$kirika_url/v1/jobs/$job_id" | jq .
```

| Endpoint | What it tells you |
| --- | --- |
| `GET /health` | The HTTP process is responding and identifies its mode. |
| `GET /ready` | Returns `200` when ready and `503` during warm-up or an outage. Check `model`, `voice`, `fallback_cache` and `audio` for the cause. Live mode includes the active model family, device and backend. |
| `GET /v1/voices` | Returns `voices` and `default_voice` for this server. No recordings, paths or transcripts are sent. |
| `POST /v1/speak` | `202` confirms queue admission. Send nonempty plain `text` and any [optional speech settings](#voices-and-delivery). The entire JSON body is limited to 16 KiB. |
| `POST /v1/speak/stream` | Send the same JSON to stream raw PCM. Set `X-Kirika-Playback: both` to include server playback. The default for this endpoint is `client`. |
| `POST /v1/jobs/{id}/playback` | Confirm client playback for a stream requested with `X-Kirika-Ack: 1`. Returns the final job. |
| `GET /v1/jobs/{id}` | Returns the state, timings, `error`, `diagnostic` and `fallback_played`. An unknown or evicted ID returns `404`. |
| `GET /v1/queue` | Lists active and pending jobs, queue estimates, profiles, mute and quiet-hours status. |
| `POST /v1/jobs/{id}/cancel` | Cancels one job. Repeating a cancellation returns its receipt. Other terminal states return `409`. |
| `POST /v1/stop` | Cancels active and pending jobs and returns the number cancelled. |
| `POST /v1/mute`, `POST /v1/unmute` | Mute with `{}` indefinitely or `{"seconds":1800}` for a fixed interval. Unmute takes no body. |
| `POST /v1/warmup` | Requests a model load and returns `202`. Poll `/ready` for `model: ready` or `simulated`. |

A successful job moves through `queued` → `synthesizing` → `playing` → `played`. Check the same job ID again if playback is still in progress. In live mode, `played` means the PipeWire player finished draining the audio. A failed job ends in `failed` even when its error announcement played successfully. Terminal states also include `streamed`, `cancelled` and `expired`. The optional `diagnostic` gives a stable reason, such as `superseded`, `server_playback_failed` or `confirmation_timeout`.

### Stream audio over HTTP

A new stream returns `200` with `X-Kirika-Job-Id` and `Content-Type: audio/pcm; rate=24000; channels=1; format=s16le`. The body is headerless, little-endian signed 16-bit mono PCM. Use `X-Kirika-Playback: file` for a silent export stream without confirmation. An admitted invalid request streams the cached explanation with status `400` or `422`. Rejected requests and duplicate receipts use JSON. Check the content type before feeding bytes to a player. Disable response buffering on any reverse proxy.

Without a confirmation request, successful delivery ends in `streamed`. Kirika clients request confirmation with `X-Kirika-Ack: 1` for audible streams. After the response ends and the player exits, send `{"played":true}` or `{"played":false}` to the playback endpoint. The shared queue waits after the stream ends for the larger of 70 seconds and the audio duration plus 10 seconds. Per-clip player drain and stream flush operations are bounded to 70 seconds. A missing or negative confirmation fails the job. A negative confirmation can include `"diagnostic":"client_playback_failed"` or `"diagnostic":"stream_interrupted"`. Early, duplicate and unexpected confirmations return `409`.

### Retry a notification safely

Use a unique event key for each notification. The same key works across the HTTP `Idempotency-Key` header, CLI `--event-id` and MCP `event_id`. It accepts 1–128 visible ASCII characters without spaces. An identical retry returns the original job's ID and current state without repeating speech or streaming audio again. Changing the text, voice, playback destination or any delivery setting under that key returns `409`. Keep omitted settings omitted on retries.

The server retains active and pending jobs and the most recent 256 terminal jobs in memory. A key can create a new notification once its job leaves history or the server restarts. A failed, cancelled or expired job still owns its key while it remains in history. Use a new key when intentionally submitting it again. Status responses and logs omit the submitted text.

### Cached errors

| HTTP response | What happens |
| --- | --- |
| `400` malformed JSON or `422` invalid message | If admitted, Kirika returns an error and a job ID, then queues a spoken explanation. Check the ID for `fallback_played`. |
| `400` invalid retry key, `401` missing or invalid token, `403` browser `Origin` header | Rejected silently. Check the key, token or request headers. |
| `413` body too large or `415` wrong media type | Shorten the request or send `Content-Type: application/json`. |
| `423` muted or quiet hours | No audible job is created. The `error` field identifies the reason. |
| `429` queue full or `503` unavailable | No new job is created. Wait for capacity or readiness before retrying. |

To try the error path using the shell function above, submit a blank message. **Live mode speaks the error aloud.**

```sh
kirika_http "$kirika_url/v1/speak" -H 'Content-Type: application/json' \
  --data '{"text":" "}' | jq .
```

Kirika plays **“I cannot recognize the text”** followed by a safe English diagnostic. If the detail exceeds ten seconds (240,000 frames at 24 kHz), Kirika discards the entire detail and plays **“the error is too big to read, but is logged”**. Ordinary notifications can run longer. Kirika splits long text at sentence boundaries where possible.

The cache contains both phrases and five fixed diagnostics. It uses the default voice, with `af_heart` for English diagnostics when a non-English Kokoro voice is selected. This lets Kirika explain a synthesis failure even when the worker has stopped. A valid but unlisted voice returns `422` with `unknown_voice` and uses the same error queue. If audio output fails, `fallback_played` stays false. Kirika checks for device recovery and restarts a failed worker for subsequent jobs. It never automatically repeats interrupted speech.

## Connect Codex and Claude Code

For a [remote desktop](#register-the-laptops-mcp-adapter), use the registration commands above. For local playback, start Kirika once and run the commands below from the project root. Use the absolute path so the agent can start the adapter from another directory.

**[Codex](https://developers.openai.com/codex/mcp/)**

```sh
codex mcp add kirika -- "$PWD/target/release/kirika" mcp
codex mcp get kirika
```

**[Claude Code](https://code.claude.com/docs/en/mcp)**

```sh
claude mcp add --transport stdio kirika -- "$PWD/target/release/kirika" mcp
claude mcp get kirika
```

Claude Code defaults to a private registration for the current project. For all your projects, add `--scope user` before `kirika` in the registration command. Open a new agent session after registering. To remove a registration, use `codex mcp remove kirika` or `claude mcp remove kirika` with the matching scope.

Each client launches its own `kirika mcp` process over stdin and stdout. Both adapters share the HTTP service's worker. With default settings, run the local service and agents as the same desktop user with the same XDG config directory. For a custom port, pass the same `--port 9000` to `serve`, `mcp`, `list-voices`, `status` and `speak --http`.

| Tool | Example arguments | Result |
| --- | --- | --- |
| `list_voices` | `{}` | Lists the server’s `voices` and `default_voice` without playing audio. |
| `speak` | `{"text":"The build finished.","voice":"test","emotion":"relief","event_id":"build-43"}` | Only `text` is required. Returns a receipt. The optional `event_id` follows the [retry rules](#retry-a-notification-safely). |
| `speech_status` | `{"id":"3e3a2b2d31f1ccd8-1"}` | Looks up the job using the server-assigned ID. |
| `speech_queue` | `{}` | Lists active and pending jobs, profiles and silence settings. |
| `cancel_speech` | `{"id":"3e3a2b2d31f1ccd8-1"}` | Cancels the specified job. |
| `stop_speech` | `{}` | Cancels active and pending jobs for all clients. |

MCP `speak` accepts the same speech fields as HTTP. Set `"wait":true` to wait for its terminal state.

### Example instructions for AI agents

Paste this into `AGENTS.md` for Codex or `CLAUDE.md` for Claude Code. Replace `kirika` with your preferred voice.

> Before the first spoken update in a session, call Kirika’s `list_voices` with `{}`. Use `kirika` if listed, otherwise use the returned `default_voice`. Pass the chosen name in `voice`.
>
> Call `speak` once when a requested build finishes or you need my input. Write one short sentence in the conversation language. Keep secrets, raw logs, paths and control tags out of `text`.
>
> For a successful build, use `emotion` of `elation`. After fixing a stubborn failure, use `relief`. When asking for a decision, use `contemplation` and `speed` of `slow`. Leave routine messages unstyled. Reserve `sfx` of `laughter` for a playful moment.
>
> Give each event a fresh `event_id`. Reuse it only when retrying the exact same arguments. If a response includes an `id`, use `speech_status` to check playback. Report any failure in chat.

Example `speak` arguments after discovering `kirika`

```json
{"voice":"kirika","emotion":"elation","sfx":"laughter","text":"All twelve tests passed!","event_id":"build-44-passed"}
```

MCP tool discovery works while the service is stopped. Calling `list_voices` requires a running server and a valid token. For `service_unreachable` or `credential_unavailable`, check the server, port and token file. The adapter reconnects on the next call. After upgrading, restart the server and open a new agent session to load the new tool definitions.

## Run standalone speech

After initialization, run these commands in the project directory as the desktop user. Each `speak` invocation loads the model once, speaks and exits. Use `--output` with a new filename to save audio silently.

```sh
./target/release/kirika speak 'All twelve tests passed.'
./target/release/kirika speak --backend cuda 'テストが12件すべて成功しました。' --output example.wav
./target/release/kirika speak --backend vulkan 'All twelve tests passed.'
./target/release/kirika bench --backend auto --pipewire --trials 30
```

`bench` launches a fresh worker for each prompt. It runs the prompt once cold and then repeats it on the same worker. Higgs uses three prompts with the same reference. Kokoro uses one prompt matching the configured voice language. Without `--pipewire`, the benchmark only measures synthesis. With it, each trial also plays through a private link between two PipeWire streams. Both streams start disconnected from default hardware. The test uses neither the microphone nor speakers.

## Diagnose setup and voice references

```sh
kirika doctor --remote-only --json
kirika doctor --local-only
kirika doctor --local-only --headless
kirika inspect-voice assistant --json
kirika inspect-voice assistant --preview --emotion happy
```

`doctor` checks the effective server address, credentials and playback readiness. The desktop build also checks local model, worker, voice library and audio setup. Use `--local-only` to check a desktop without a running service, `--headless` to skip the desktop sink check, or `--remote-only` to check the client route. Diagnostic failures produce a nonzero exit status.

`inspect-voice` is a local desktop command. Omit the voice name to inspect the default. Its JSON includes reference details, transcripts and import metadata, which can contain private paths or speech. `--preview` plays an installed recording through PipeWire without synthesizing speech. Add `--emotion happy` or another installed expressive reference to preview that recording.

## Choose the GPU

For a **4 GB laptop GPU**, choose Kokoro. The Higgs Q8 file alone is 4.75 GiB. In earlier tests on an RTX 3060, whole-board usage rose by 5.42 GiB on CUDA and 5.07 GiB on Vulkan. The [audio.cpp Q8 report](https://github.com/0xShug0/audio.cpp/blob/main/docs/reports/gguf_q8_performance.md) reports a 5.9 GiB peak for Higgs.

Automatic GPU discovery prefers CUDA on NVIDIA hardware and tries Vulkan if CUDA is unavailable. Other supported GPUs use Vulkan. Explicit `cuda` and `vulkan` modes fail if the requested backend is unavailable. Software renderers are excluded. Once model loading starts, any error is returned directly.

Use `--device` with a unique description substring, worker device name or PCI address. Prefer a PCI address such as `0000:01:00.0` to identify the same card across workers with different indexes. Multiple matching devices cause an error. Use `--device auto` to clear a selector. Selecting CPU also clears a saved GPU selector. You cannot specify CPU with a GPU device.

`setup` and `init` save inference settings. Backend options on `serve`, standalone `speak` or `bench` apply to that invocation. A previous `backend = "vulkan"` stays in effect until explicitly changed. To register both workers and enable automatic selection on an existing installation, run

```sh
./target/release/kirika init --backend auto \
  --cuda-engine .local/cuda/audiocpp_server \
  --vulkan-engine .local/portable/audiocpp_server
```

You can supply just one worker. The legacy `--engine` path applies to any backend without a dedicated path. Repeating `init` preserves omitted settings and reuses the existing voice.

## Reproduce the installation

The tested setup uses Ubuntu 26.04 on x86-64, Rust 1.100, a C compiler, the NVIDIA driver, `nvidia-smi`, WirePlumber (`wpctl`), PipeWire tools (`pw-play`, `pw-record`, `pw-link`, `pw-profiler`), GNU coreutils, curl, tar and `dpkg-deb`. The HTTP examples also use `jq`. See [GPU selection and memory requirements](#choose-the-gpu) before downloading the model.

If you already have a compatible [audio.cpp worker](https://github.com/0xShug0/audio.cpp/releases/tag/v0.9.8-mr3-acemusic) and [Higgs Audio v3 TTS 4B Q8 GGUF](https://huggingface.co/audio-cpp/audio.cpp-gguf/tree/3992b70f14da9eea86d85097c0105619177096c2/Higgs-Audio-v3-TTS-4B-GGUF), substitute your paths below. This example uses one CUDA worker. For Vulkan, use `--vulkan-engine` with the Vulkan executable.

```sh
cargo build --release --locked
./target/release/kirika init --voice test --backend auto \
  --model .local/models/higgs-audio-v3-tts-4b-q8_0.gguf \
  --cuda-engine .local/cuda/audiocpp_server
```

For a fresh checkout, the following recipe downloads both workers, the private CUDA libraries and the model. Allow about 5.1 GB for the weights plus space for the binaries, archives and Rust build. Review [Boson’s model license](https://huggingface.co/bosonai/higgs-tts-3-4b/blob/main/LICENSE) before use.

<details>
<summary>Download, verify and initialize the tested Linux build</summary>

Run these commands from the project root. The portable Vulkan archive was used on the benchmark machine.

```sh
set -e
cargo build --release --locked
mkdir -p .local/portable .local/models .local/cuda/lib
tag=v0.9.8-mr3-acemusic
base="https://github.com/0xShug0/audio.cpp/releases/download/$tag/audio-$tag"
archive=.local/portable/vulkan-portable.tar.gz
curl -fL --retry 3 -o "$archive" "$base-bin-ubuntu-x64-vulkan-portable.tar.gz"
echo "fb6d918539859dd72f61f8b1db73ba10cf171e75524cefb8a17863a35a75bf4d  $archive" | sha256sum --check
tar -xzf "$archive" -C .local/portable --wildcards ./audiocpp_server ./LICENSE ./model_specs/higgs_audio_tts.json './libggml*.so*'

(
  cd .local/cuda
  curl -fL --retry 3 -o worker.tar.gz "$base-bin-ubuntu-x64-cuda12.8-colab.tar.gz"
  echo '509b75baeb8473c02f117c2dcf58433f8c44f9097e16834b99bf6ca64fd9a7e7  worker.tar.gz' | sha256sum --check
  tar -xzf worker.tar.gz ./audiocpp_server ./LICENSE ./model_specs/higgs_audio_tts.json
  curl -fL --retry 3 -o runtime.tar.gz "$base-cudart-ubuntu-x64-cuda12.8.tar.gz"
  echo 'ab412d36cfb21870f3876ae11942e634bc3e581dbfe68a2be08bd47528a58ad2  runtime.tar.gz' | sha256sum --check
  tar -xzf runtime.tar.gz -C lib
  curl -fL --retry 3 -o nccl.deb 'https://developer.download.nvidia.com/compute/cuda/repos/ubuntu2404/x86_64/libnccl2_2.25.1-1+cuda12.8_amd64.deb'
  echo '6f5e4ae46de66133bc9699338b5a60871f3e42e0ad1601563a7612d96812eb3f  nccl.deb' | sha256sum --check
  dpkg-deb --fsys-tarfile nccl.deb | tar -xf - -C lib --strip-components=4 \
    ./usr/lib/x86_64-linux-gnu/libnccl.so.2.25.1 ./usr/lib/x86_64-linux-gnu/libnccl.so.2
)

file=higgs-audio-v3-tts-4b-q8_0.gguf
revision=3992b70f14da9eea86d85097c0105619177096c2
curl -fL --retry 3 -C - -o ".local/models/$file" "https://huggingface.co/audio-cpp/audio.cpp-gguf/resolve/$revision/Higgs-Audio-v3-TTS-4B-GGUF/$file"
echo "cfa5cc01adcd199dfcf1baf0f610aa474cda83418fd1802aa6defa82d956a0e4  .local/models/$file" | sha256sum --check
./target/release/kirika init --voice test --backend auto --model ".local/models/$file" \
  --cuda-engine .local/cuda/audiocpp_server \
  --vulkan-engine .local/portable/audiocpp_server
```

The CUDA 12.8 worker needs [NVIDIA NCCL](https://docs.nvidia.com/deeplearning/nccl/install-guide/index.html) even on a single GPU. The commands extract the native library and its `libnccl.so.2` symlink from NVIDIA's Ubuntu package into the worker's private `lib/` directory. Kirika prepends that directory to `LD_LIBRARY_PATH` for the worker and its probes only. If you already have a compatible system-wide NCCL installation, skip the download, verification and extraction of `nccl.deb`. The private copy takes precedence when present.

</details>

After `init` finishes, [start the foreground service](#run-the-http-service). Initialization saves absolute paths. If you move the checkout, rerun `init` with updated paths.

## Voice persistence and recovery

Higgs uses **zero-shot voice cloning**. The first `init --voice test` generates a synthetic recording and stores it with the script. Each voice has a base reference pair and can have optional emotion references. Kirika configures [audio.cpp voice presets](https://github.com/0xShug0/audio.cpp/blob/v0.9.8-mr3-acemusic/app/server/README.md#voices) once at startup. Switching voices between notifications reuses the same worker and model weights.

| Default location | Contents |
| --- | --- |
| `~/.config/kirika/config.toml` | Worker and model paths, `model_family`, `backend`, device selection, Higgs `voice_dir`, `languages`, `kokoro_voice` and `kokoro_voices` |
| `~/.config/kirika/client.json` | Saved HTTP server address, private token file path and playback destination for the CLI and MCP |
| `~/.config/kirika/token` | Private HTTP bearer token, mode `0600` |
| `~/.local/share/kirika/voices/<name>/` | Matching `reference.wav` and `reference.txt` for each voice |
| `~/.cache/kirika/errors/` | Spoken prompts keyed by model identity, reference or preset, and prompt set |
| `~/.local/state/kirika/errors.log` | Redacted diagnostics, also written to stderr. One previous file is retained at 1 MiB. |

The corresponding XDG variables are `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_CACHE_HOME` and `XDG_STATE_HOME`. Keep credentials, recordings and transcripts outside version control.

### Import recordings

Use **one speaker per import**. Kirika does not separate speakers or remove backing music. Choose clear recordings, check your rights and obtain the speaker’s explicit, verifiable consent under [Boson’s license](https://huggingface.co/bosonai/higgs-tts-3-4b/blob/main/LICENSE).

Run the one-time [setup script](scripts/setup-import.sh) from the repository root on the desktop. It supports Linux x86-64 and ARM64 and needs FFmpeg, curl, tar with gzip and bzip2, and sha256sum. It downloads a checksum-verified CPU build of [ONNX Runtime](https://github.com/microsoft/onnxruntime/releases/tag/v1.32.0) and the [Silero VAD](https://github.com/snakers4/silero-vad/tree/v5.1.2) and [SenseVoiceSmall](https://k2-fsa.github.io/sherpa/onnx/sense-voice/pretrained.html) models.

**Upgrading an existing importer?** Run setup again in the same tools directory. It reuses verified models and installs the native runtime. Existing voices need no conversion. If you reimport a recording, confidence scores and individual transcribed words may differ.

```sh
cargo build --release --locked
./scripts/setup-import.sh
```

The Rust importer uses FFmpeg to decode media and loads ONNX Runtime only during `import-voice`. Once set up, imports run offline on the CPU without a GPU, a Higgs installation or a previous `init`. Speech playback still requires the [desktop setup](#reproduce-the-installation).

Stop `kirika serve` before importing. Choose a new [voice name](#add-a-named-voice). Run **one** of the following examples.

```sh
./target/release/kirika import-voice --name assistant --source ./recordings
./target/release/kirika import-voice --name assistant --source greeting.wav --source replies.flac
./target/release/kirika import-voice --name assistant --source interview.mkv --audio-stream 1 --language ja
```

- Directories are scanned recursively, skipping symlinks, hidden entries and unrelated extensions. Common inputs include WAV, AIFF, MP3, AAC, M4A, FLAC, Ogg, Opus, WMA, MP4, MKV, MOV, WebM, AVI and MPEG-TS. Explicit files are probed regardless of extension. Codec support depends on the installed FFmpeg build.
- The first audio stream is used by default. `--audio-stream 1` selects the second audio stream. The selection applies to all inputs.
- `--language` guides transcription of the imported recordings only. It defaults to `auto` and accepts `en`, `ja`, `zh`, `yue` or `ko`.
- Setup defaults to `${XDG_DATA_HOME:-$HOME/.local/share}/kirika/import`. For a project-local installation, run `./scripts/setup-import.sh .local/import` and add `--tools-dir .local/import` to each import. Use a trusted tools directory because Kirika loads its native ONNX Runtime library.
- Invalid recordings are reported on stderr and skipped. Kirika discards candidates from any file whose decoder fails, including a failure near the end of the file. If no usable speech remains, the command fails without installing a voice. A successful import prints a JSON summary. It leaves the original recordings, existing voices and default voice unchanged.

#### How Kirika selects a reference

Kirika splits speech at pauses, limits continuous segments to 20 seconds and rejects silent, heavily clipped, non-speech or untranscribable segments and clips shorter than one second. It keeps the highest-scoring candidate for each detected emotion. Ranking favors strong emotion and transcription scores, a high fraction of speech, 8–15 seconds of audio and little clipping. A neutral clip becomes the base when available. Otherwise the highest-scoring clip becomes the base. Uncertain detections can serve as a base only.

Each selected clip is saved as a 24 kHz mono PCM16 `reference.wav` with a UTF-8 `reference.txt`. The base is at the voice root. Expressive references live under `emotions/<label>/`. Standalone, HTTP and MCP speech automatically use the matching pair while retaining the requested Higgs delivery tag.

| Requested `--emotion` | Preferred reference |
| --- | --- |
| `elation`, `amusement`, `enthusiasm` | `happy` |
| `anger`, `sadness`, `surprise` | `angry`, `sad`, `surprised`, respectively |
| `fear`, `disgust` | `fearful`, `disgusted`, respectively |
| Other, omitted or unavailable | Base |

**Review the results before restarting the server.** Transcription can miss words, and a subdued emotional reading can be classified as neutral. The private `metadata.json` records the source, start time in seconds, duration and scores for each winner. `emotion_score` excludes the model’s unknown token. `unknown_score` gives its original weight. Kirika treats scores below 0.55 for a named label or above 0.95 for unknown as ambiguous. Use these scores to compare clips. Their values are uncalibrated. Correct transcripts as needed and keep the entire voice directory private.

```sh
voice="${XDG_DATA_HOME:-$HOME/.local/share}/kirika/voices/assistant"
cat "$voice/metadata.json"
cat "$voice/reference.txt"
pw-play "$voice/reference.wav"
./target/release/kirika speak --voice assistant --emotion elation 'All twelve tests passed!'
```

Run `./target/release/kirika init --voice assistant` only to make the imported voice the default. Restart the server and check `./target/release/kirika list-voices`. Clients see one public name per voice. Only the desktop needs the reference files.

### Add a named voice

On the desktop, stop `kirika serve` before changing the library. Choose a case-sensitive name of 1–64 ASCII letters, digits, underscores or hyphens, starting with a letter or digit.

**To generate another synthetic voice**, run these commands after the first installation.

```sh
./target/release/kirika init --voice kirika --seed 77
./target/release/kirika init --voice test
```

The first command creates `kirika` and makes it the default. The second restores `test` as the default and keeps both voices available. Skip the second command to keep `kirika` as the default. `init` reuses an existing pair regardless of seed.

**To use your own reference**, create a new directory for the voice and place both files in it before running `init`. The WAV must be non-silent 24 kHz mono PCM16 lasting 1–60 seconds. Its UTF-8 plain-text transcript should match the words spoken. Before using a human recording, review [Boson’s license](https://huggingface.co/bosonai/higgs-tts-3-4b/blob/main/LICENSE), obtain the speaker’s explicit, verifiable consent and confirm your rights to the recording.

```sh
voices="${XDG_DATA_HOME:-$HOME/.local/share}/kirika/voices"
mkdir -m 700 "$voices/assistant" &&
  install -m 600 /path/to/sample.wav "$voices/assistant/reference.wav" &&
  install -m 600 /path/to/transcript.txt "$voices/assistant/reference.txt"
```

Run `./target/release/kirika init --voice assistant` only if you want to make it the default. Start `serve` again, then check `./target/release/kirika list-voices` in another terminal. Every valid voice in this directory is available to authenticated clients. Store backups outside the library.

### Recover a voice

Back up the entire voice directory, including any emotion subdirectories and `metadata.json`. An incomplete default voice prevents startup. Kirika skips invalid additional voices and ignores symlinked directories during discovery. Use regular files for each pair. To repair a voice, stop Kirika, restore the matching pair and restart `serve`. An **absent directory** lets `init` generate a new synthetic voice.

Existing configurations retain their default `voice_dir`. Its directory name identifies the voice, with `default` as a fallback for legacy names outside the naming rules. The configured default takes precedence over a library entry of the same name. Each default reference pair gets its own error cache. Startup checks the cache and regenerates missing or invalid clips.

The CLI passes the voice presets to the worker through a private settings file and receives PCM16 over a Unix socket. Ctrl+C cancels standalone speech. On Linux, if Kirika dies abruptly, the kernel terminates its child processes. The next worker launch with the same profile and runtime directory clears any leftover `worker.sock` and `worker.json` before starting. An idle worker failure triggers automatic recovery within a running server. If the CLI itself exits, start it again with `./target/release/kirika serve`.

## Optional systemd startup

For startup at login, initialize Kirika and check foreground playback first. Stop the foreground process with Ctrl+C. Run the following commands from the repository root as your desktop user, without sudo. The [user unit](systemd/kirika.service) runs `kirika serve` with your saved backend and default port. The agents continue to launch their own adapters.

```sh
cargo build --release --locked
install -Dm755 target/release/kirika "$HOME/.local/bin/kirika"
install -Dm644 systemd/kirika.service "$HOME/.config/systemd/user/kirika.service"
systemd-analyze --user verify "$HOME/.config/systemd/user/kirika.service"
systemctl --user daemon-reload
systemctl --user enable --now kirika.service
systemctl --user status kirika.service --no-pager
"$HOME/.local/bin/kirika" status
```

The unit waits for PipeWire and WirePlumber startup. Kirika retries audio discovery while the device comes online. The process can be active while the GPU is warming up. Wait for `"ready":true` from `kirika status` before sending messages. Inspect or follow startup and recovery logs with `journalctl --user -u kirika.service -n 50 -f`.

The [restart policy](https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html) retries a failed process after five seconds. To upgrade, repeat the build and binary installation, then run `systemctl --user restart kirika.service`. If the unit changed, reinstall it and run `systemctl --user daemon-reload` before restarting. Restart agent sessions to load a rebuilt adapter.

To [listen on all IPv4 interfaces](#listen-on-all-ipv4-interfaces) under systemd, run `systemctl --user edit kirika.service`, save this override and run `systemctl --user restart kirika.service`. The empty line for `ExecStart` clears the original command.

```ini
[Service]
ExecStart=
ExecStart=%h/.local/bin/kirika serve --bind 0.0.0.0
```

To [disable login startup](https://www.freedesktop.org/software/systemd/man/latest/systemctl.html) and return to the foreground workflow, run

```sh
systemctl --user disable --now kirika.service
./target/release/kirika serve
```

## Test queue behavior

The silent simulator uses 150 ms of synthesis and 350 ms of playback per job by default. Streaming sends zero-valued samples through the client player. To see HTTP `429`, start the slower simulator below and submit three distinct notifications in quick succession. One plays, one waits and the third is rejected.

```sh
./target/release/kirika serve --simulate --queue-capacity 1 --synthesis-ms 500 --playback-ms 3000
```

For failure testing, use `serve --simulate --simulate-failure synthesis` to simulate a successful fallback after an inference error, or `serve --simulate --simulate-failure playback` to simulate output failure. Each setting affects every job until shutdown.

To exercise real inference privately, use a new recording directory under an existing parent.

```sh
mkdir -p runs
./target/release/kirika serve --isolated-dir runs/listening-test
```

Kirika routes audio through isolated PipeWire ports and saves WAVs by job ID and part number. Use this mode only for messages you want to record. Normal serving saves no notification audio.

Job status includes `queue_wait_ms`, `first_pcm_ms`, `synthesis_ms` and `playback_ms`. Synthesis and playback overlap, so their sum overstates elapsed time. Isolated playback also measures `pipewire_ms` from dispatch to the first signal and counts `pipewire_xruns`. Unmeasured values are `null`.

## Benchmark protocol

To run the benchmark with IP sockets disabled for Kirika and its children, use this one-shot user command. It leaves no installed service or startup entry.

```sh
systemd-run --user --wait --pipe --collect --same-dir \
  --property=RestrictAddressFamilies="AF_UNIX AF_NETLINK" \
  --property=NoNewPrivileges=yes \
  "$PWD/target/release/kirika" bench --trials 30 --pipewire
```

Use `--out <new-directory>` to override `runs/<timestamp>/`. Each run writes a summary, per-request JSON lines, available GPU samples and the cold and first warm WAV for each prompt. The WAVs contain the generated PCM before playback.

- Trial 0 includes a new worker, with startup time recorded separately. The summary adds startup to the cold latency. Device discovery runs once before timing. OS file caches remain intact. Warm trials 1–30 use seeds 43–72. Percentiles use nearest rank.
- First PCM measures time from requesting synthesis to decoding the first chunk. First signal measures the arrival of a chunk containing a sample at or above −40 dBFS. PipeWire latency includes buffering, stream setup and the time until that threshold is observed at the linked input port. It excludes the sound card, headphones and room.
- Real-time factor (RTF) is synthesis duration divided by generated audio duration. Values under 1 mean generation is faster than playback. The reported generation time does not wait for the playback queue to drain.
- Predicted gaps simulate a real-time consumer with the configured initial buffer. PipeWire xruns are separate observations from the output stream's profiler counter. GPU memory and utilization are whole-board readings sampled approximately every 100 ms and include the desktop.
- `summary.json` records the requested and active backend, worker build, device identity and any fallback reason. Kirika verifies the worker's backend and model device before synthesis. It records peak worker RSS from Linux procfs where available. GPU runs query `nvidia-smi` by PCI address. CPU runs skip GPU monitoring. When monitoring is unavailable, timing results remain available and `gpu` and `gpu_activity_confirmed` are null.

## Development checks

```sh
cargo fmt --check
cargo clippy --locked --all-targets --no-default-features -- -D warnings
cargo test --locked --no-default-features
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked
cargo test --locked --test http loopback_cli -- --ignored --nocapture
cargo test --locked --test http wildcard_bind -- --ignored --nocapture
cargo test --locked --test http two_adapters -- --ignored --nocapture
cargo test --locked --test http remote_cli_and_adapter -- --ignored --nocapture
cargo test --locked --test http remote_playback -- --ignored --nocapture
cargo test --locked --test http live_http -- --ignored --nocapture
cargo test --locked --test http voice_cache_and_cli_recovery -- --ignored --nocapture
cargo test --locked isolated_probe -- --ignored --nocapture
cargo test --locked --test mock_worker -- --include-ignored
```

The default Rust tests cover speech segmentation, ranking, transcription decoding and file discovery without downloading models. The optional [end-to-end import test](tests/import.rs) uses a temporary library and an FFmpeg build with the flite filter. With the [import tools](#import-recordings) installed, run

```sh
tools="${XDG_DATA_HOME:-$HOME/.local/share}/kirika/import"
KIRIKA_TEST_IMPORT_DIR="$tools" cargo test --locked --test import -- --include-ignored
```

To test the client-only CLI and MCP adapter against a separately built desktop simulator, run

```sh
cargo build --release --locked
KIRIKA_TEST_SERVER_BIN="$PWD/target/release/kirika" \
  cargo test --locked --no-default-features --test http remote_cli_and_adapter -- --ignored
KIRIKA_TEST_SERVER_BIN="$PWD/target/release/kirika" \
  cargo test --locked --no-default-features --test http saved_desktop_settings -- --ignored
KIRIKA_TEST_SERVER_BIN="$PWD/target/release/kirika" \
  cargo test --locked --no-default-features --test http remote_playback -- --ignored
```

The mock-worker tests launch a [Rust fixture](tests/fixtures/mock_worker.rs) over a Unix domain socket. They exercise long WAV export, worker recovery, idle unload, warmup and audio recovery without a GPU or PipeWire session. The service tests also use loopback TCP.

The loopback and MCP tests use a temporary configuration. The wildcard test briefly opens an authenticated simulator on all IPv4 interfaces. The live HTTP test requires the initialized test voice, GPU and a desktop PipeWire session. Stop any running server first. The test checks real English, Japanese and cached error playback on isolated ports.

The [lifecycle test](tests/http/lifecycle.rs) creates two synthetic voices in a temporary profile, damages only its own cache and interrupts its own processes. It requires Linux procfs and the installed workers. The `isolated_probe` test uses an isolated tone.

The opt-in [client integration test](tests/http/agents.rs) checks that HTTP, Codex CLI and Claude Code share one worker. Stop the resident service first. Run this on a desktop with an initialized voice, GPU and PipeWire session. If either client is outside your `PATH`, supply its absolute path.

```sh
KIRIKA_TEST_CODEX="$(command -v codex)" \
KIRIKA_TEST_CLAUDE="$(command -v claude)" \
  cargo test --locked --features agent-tests --test http http_codex_and_claude -- --ignored --nocapture
```
