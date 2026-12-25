# Installation and maintenance

Run setup as the user who will run Kirika. Pick the role that matches where you want to generate and hear speech.

- **Desktop** needs a [CPU or supported GPU](#choose-a-model-and-hardware), curl, GNU tar, gzip, PipeWire utilities and WirePlumber. The CUDA installer also uses `dpkg-deb` to extract NVIDIA libraries locally. Automatic worker downloads target Linux x86-64. Use `--engine /path/to/audiocpp_server` for an existing worker.
- **Headless** skips desktop audio checks. Choose [client playback](remote.md#choose-where-to-listen). The service listens on loopback until you explicitly [configure network access](remote.md#listen-on-all-ipv4-interfaces).
- **Client** needs the [server address and a private token file](remote.md#configure-the-laptop). Install `pw-play` to play on the client.

## Install from source

From a checkout, run the wizard with Rust and a C compiler installed.

```sh
cargo run --release --locked -- setup
```

The Linux release build uses Rust 1.100.0. For a pinned worker and model or a setup without the wizard, see [manual installation](manual-install.md).

## Install a GitHub release

Check [GitHub Releases](https://github.com/Tarick/kirika/releases) for a compatible Linux build. If one is available, the installer downloads it and launches the same wizard. It needs Bash, curl, awk and GNU coreutils. You can [inspect the installer](../install.sh) first. It compares the binary with the SHA-256 checksum in the same release.

```sh
curl -fsSL https://raw.githubusercontent.com/Tarick/kirika/main/install.sh | bash
```

For the smaller client build, use the following command.

```sh
curl -fsSL https://raw.githubusercontent.com/Tarick/kirika/main/install.sh | bash -s -- --client
```

The release workflow targets Linux x86-64 for desktop and client builds, plus ARM64 for the client. It builds on Ubuntu 24.04. Use a compatible glibc system with Linux 5.6 or newer for installation management. Set `KIRIKA_VERSION` on the Bash side of the pipe to select a release tag. For a manual download, verify the asset against `SHA256SUMS`, make it executable and run it with `setup` from outside the destination directory.

## First run

Setup [recommends a model and hardware](#choose-a-model-and-hardware) and checks the worker before downloading weights. Allow additional space for workers, temporary archives and optional voice analysis tools. Review the [Kokoro model card](https://huggingface.co/hexgrad/Kokoro-82M) or [Higgs license](https://huggingface.co/bosonai/higgs-tts-3-4b/blob/main/LICENSE) before downloading. Rerun the same command to resume interrupted downloads.

The default executable is `~/.local/bin/kirika`. Add `~/.local/bin` to your `PATH` if necessary. The examples below use `kirika` for the installed binary.

For a CLI test, if the service isn’t already running, run `kirika serve` on the desktop or `kirika serve --headless` on a headless machine. From another terminal on a desktop, try

```sh
kirika status
kirika notify "Installation completed."
```

To choose the installation type up front, use `kirika setup local` for desktop speech, `kirika setup headless` for a server without desktop audio or `kirika setup client` for the CLI and MCP adapter. Add `--help` after the mode to see its options. The client-only build supports only the client role. The release installer still uses `--client` to select the client binary.

### Run setup again

Run `kirika setup` from the installed executable, or pass the same `--home DIR` when using a separate build. Setup keeps the installation type, storage, startup mode, import tools and integrations. You can omit `--client`, `--headless` and `--portable` on a repeat run.

A client keeps its saved server, token path and playback destination. If you configured a server with `kirika config` before installing, setup defaults to a client when there is no local speech configuration or explicit local speech option.

For local speech, review the saved model, hardware, languages and voices together. Press Enter to keep them or choose a setting to change. To change other settings, pass the corresponding option, such as `--startup manual` or `--with-import`. Use `--yes` to skip the review and confirmation.

Setup reuses installed weights, current workers and complete voice import tools, including tools installed with `scripts/setup-import.sh`. Missing components, a newer pinned worker release or new language requirements can still require downloads. Setup checks managed files against their installation record and leaves independently installed tools under your control.

### Shell completions

Desktop and client setup generate Bash and Zsh completions for the installed binary. Setup uses `$XDG_DATA_HOME` (default `~/.local/share`) even with a custom `--home`. It leaves shell startup files alone. Run `kirika repair` to restore missing scripts using the installed binary’s commands. A custom home remembers the original script locations even if `$XDG_DATA_HOME` changes.

- **Bash** loads `bash-completion/completions/kirika` automatically when `bash-completion` is enabled. Otherwise run `source "${XDG_DATA_HOME:-$HOME/.local/share}/bash-completion/completions/kirika"` in the current shell.
- **Zsh** looks for `_kirika` on `fpath`. If needed, add the following line to `~/.zshrc` before `compinit` or your shell framework starts.

```zsh
fpath=("${XDG_DATA_HOME:-$HOME/.local/share}/zsh/site-functions" $fpath)
```

If you don't already initialize Zsh completion, follow that line with `autoload -Uz compinit && compinit`. Open a new shell and try `kirika spe` followed by Tab.

## Choose a model and hardware

Choose the [languages](#choose-speech-languages) you want during setup. For languages supported by Kokoro and Higgs, fresh installations use the hardware recommendations below. Choose `model`, `hardware`, `languages` or `voices` to adjust the recommendation. Choose `detect` to clear previous choices and recompute both. Enter keeps the displayed choices. Setup tests speech silently before saving the configuration.

For **Qwen3-TTS 0.6B Base**, first [import a recording](voices.md#import-recordings) or reuse an existing Higgs voice. Select Qwen explicitly with `kirika setup --model-family qwen3-tts --backend cpu --voice assistant --languages en,ja`. The managed CPU installation includes the Q8 Base model (1.99 GB) and the [speaker export](voices.md#train-and-export-a-qwen-speaker) converter. The worker also needs memory for synthesis. Leave room for the operating system and other processes on a 4 GB machine.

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
- **Automatic** picks the model during setup. At runtime `--backend auto` uses the GPU for Higgs and the CPU for Kokoro and Qwen unless a GPU device is selected. A startup failure never triggers a second model download. CPU and GPU are separate modes without partial offloading.
- **Switching** retains previous settings for omitted choices, including the selected model. Specify both flags to change both. Setup keeps previously downloaded models and Higgs recordings. For an external GGUF pass `--model /path/to/file.gguf` when switching back. External GGUFs must contain the audio.cpp family tag.
- **Verification** is available through `kirika paths --json`, `kirika doctor local` and, while serving, `kirika status`. Live status includes `model_family`, `requested_backend`, `backend`, `device` and `default_voice`. Model selection lives on the server. HTTP and MCP clients use its active model.

## Choose speech languages

Enter language codes separated by commas, with the default first. For English and Japanese on a CPU, use the wizard or run

```sh
kirika setup --model-family kokoro --backend cpu --languages en,ja
```

To **add Japanese** to an existing installation, run `kirika setup --add-language ja` on the server. Stop a manually started server first. Setup keeps the existing hardware and default voice. To choose a different Japanese voice, add `--language-voice ja=jm_kumo`. Setup silently tests the selected languages before saving.

- **Kokoro Compact** (190 MB) supports US and British English (`en-US`, `en-GB`), Spanish (`es`), French (`fr`), Hindi (`hi`), Italian (`it`), Brazilian Portuguese (`pt-BR`) and Mandarin (`zh`). Install the eSpeak NG runtime and language data for English diagnostics and other languages. Ubuntu packages are `libespeak-ng1` and `espeak-ng-data`.
- **Kokoro Multilingual** (933 MB) adds the UniDic dictionary for Japanese (`ja`). Setup selects this file when you request Japanese and keeps any existing compact file. If you supply `--model` yourself, use the [multilingual GGUF](https://huggingface.co/audio-cpp/audio.cpp-gguf/tree/main/Kokoro-82M-GGUF). On Linux x86-64, setup uses `dpkg-deb` to extract a private copy of MeCab when needed. You can also install `libmecab2` or set `AUDIOCPP_MECAB_LIBRARY` to the absolute library path.
- **Qwen3-TTS** supports `en`, `ja`, `zh`, `ko`, `de`, `fr`, `ru`, `pt`, `es` and `it`. English-only and Japanese-only setup use the same multilingual weights. Use `speak --language ja` to specify the language for a particular notification.
- **Higgs** detects languages directly. Setup also has test sentences for German (`de`), Korean (`ko`), Polish (`pl`), Russian (`ru`) and Ukrainian (`uk`). The [full language list](https://huggingface.co/bosonai/higgs-tts-3-4b#supported-languages) is broader.

Kokoro chooses one voice per request. Kana identifies Japanese. For Han characters alone, Kirika favors Mandarin unless Japanese is the default or Japanese is selected without Mandarin. For Latin text, Kirika chooses among configured languages and falls back to the default for uncertain results. Use `--language` to resolve ambiguity. A voice supplied directly or through a profile takes precedence. After setup, start the server again to try these examples.

```sh
kirika notify 'All tests passed.'
kirika notify 'テストが完了しました。'
kirika notify --language ja '先生'
kirika notify --voice jm_kumo 'おはようございます。'
```

## Choose the GPU

For a **4 GB laptop GPU**, use `kirika setup --model-family kokoro --backend gpu` to run Kokoro on the GPU. The Higgs Q8 file alone is 4.75 GiB. In earlier tests on an RTX 3060, whole-board usage rose by 5.42 GiB on CUDA and 5.07 GiB on Vulkan. The [audio.cpp Q8 report](https://github.com/0xShug0/audio.cpp/blob/main/docs/reports/gguf_q8_performance.md) reports a 5.9 GiB peak for Higgs.

For NVIDIA, check that `nvidia-smi -L` lists your GPU. Managed setup uses this check to decide whether to download the CUDA worker in automatic GPU mode. It installs the CUDA 12.8 runtime and NCCL privately, so you only need the NVIDIA driver and utilities for CUDA inference. Vulkan needs the system Vulkan loader and a compatible driver.

Kirika asks audio.cpp to list devices for each backend. Automatic GPU discovery prefers CUDA on NVIDIA hardware and tries Vulkan if CUDA is unavailable. Explicit `cuda` and `vulkan` modes fail if the requested backend is unavailable. Once model loading starts, any error is returned directly.

Vulkan supports integrated and discrete GPUs. Without a selector, Kirika prefers a discrete GPU when both are present. To use an integrated GPU, select it by name or PCI address. For example, on a laptop with Intel Iris Xe graphics, run

```sh
kirika setup --model-family kokoro --backend vulkan --device Iris
```

Setup excludes shared system memory from its dedicated VRAM estimate. With `--backend vulkan --device NAME`, you can select any device the worker lists for Vulkan, including a software renderer. Automatic discovery skips software renderers.

Use `--device` with a unique description substring, worker device name or PCI address. Prefer a PCI address such as `0000:01:00.0` to identify the same card across workers with different indexes. Multiple matching devices cause an error. Use `--device auto` to clear a selector. Selecting CPU also clears a saved GPU selector. You cannot specify CPU with a GPU device.

`setup` and `voices default` save inference settings. Backend options on `serve`, standalone `speak`, `bench` or local `doctor` checks apply to that invocation. A previous `backend = "vulkan"` stays in effect until explicitly changed.

## Configure existing files

Stop the service first. Use `setup local --configure-only` on a desktop or `setup headless --configure-only` to skip the PipeWire check. Both commands run without prompts and use existing files. They skip installation, downloads, shell completions, startup changes and agent integrations. You can run them directly from a checkout or update a managed installation.

For example, to configure a [local Higgs model](manual-install.md) and both workers, run

```sh
kirika setup local --configure-only --backend auto \
  --model .local/models/higgs-audio-v3-tts-4b-q8_0.gguf \
  --cuda-engine .local/cuda/audiocpp_server \
  --vulkan-engine .local/portable/audiocpp_server
```

You can supply just one worker. Use `--engine` for backends without a dedicated path. Omit the paths on subsequent runs to reuse the saved files. For example, `kirika setup headless --configure-only --backend cpu` switches an existing server to CPU. For [Qwen CustomVoice](voices.md#packaged-speakers) use `--model` with `--speaker` and optionally `--speaker-instructions`.

Setup checks the worker, tests speech for the selected languages, prepares the spoken error cache and creates a private token if needed. It replaces `config.toml` only after the checks pass. A fresh Higgs setup generates a neutral `test` reference by default. Use `--voice NAME` to select an existing reference or [create another voice](voices.md#add-a-named-voice) separately.

## Model catalog

The desktop build includes the [bundled catalog](../models.toml). Browse it before setup or after installation. `models list` shows only the speech models registered on this machine.

```sh
kirika models catalog
kirika models catalog --json
```

After managed setup, download a package by ID. Each command prints the local file or directory path. Downloads leave the running speech configuration unchanged.

```sh
kirika models download qwen-voicedesign
kirika models download qwen-base-bf16
```

The [voice designer](voices.md#design-a-voice) uses the first package. [Training and verification](voices.md#train-and-export-a-qwen-speaker) use the second. These commands discover the built-in packages in the configured models directory. You can still specify a local file with `--model` or a snapshot directory with `--base`.

For an inference package, stop the server and use `kirika models add custom --download qwen-custom-0.6b` to download and register it in one step. See [multiple models](voices.md#use-several-models-together). GGUFs must include the audio.cpp family tag. Qwen speech models must include a readable embedded configuration. The package ID selects the download. The first argument names the worker model.

Model configuration requires an explicit `model_family`. The `models add` command reads the GGUF tag directly. Use `--model-family` with `setup` to choose a managed speech model. Complete any pending model transfers before switching versions because partial downloads are keyed by SHA-256.

Kirika checks byte counts and SHA-256 hashes. Repeating a command reuses matching files and resumes interrupted transfers. A conflicting file is left untouched. A snapshot is verified one file at a time. Rerun the command to finish an incomplete snapshot.

### Add packages without rebuilding

Create `models.toml` beside `config.toml` in the configuration directory shown by `kirika paths`. The default is `~/.config/kirika/models.toml`, or `DIR/config/models.toml` with `--home DIR`. Kirika loads the file on each catalog or download command. Pick a new ID for each package. Built-in IDs are reserved.

This example uses placeholder values. Replace the source, filename, size and checksum with those of a trusted, compatible GGUF. Pin the HTTPS source directory to a specific revision. Kirika appends a slash and the filename.

```toml
[models.my_voice_pack]
family = "qwen3-tts"
purpose = "inference"
format = "gguf"
description = "My packaged speakers"
source = "https://example.org/voices/resolve/REVISION"
filename = "speakers.gguf"
size = 123456
sha256 = "REPLACE_WITH_64_LOWERCASE_HEX_DIGITS"
```

```sh
kirika models catalog --plain
kirika models download my_voice_pack
# With the service stopped, reuse the downloaded file.
kirika models add extra --download my_voice_pack --prefix extra-
```

Use `higgs`, `kokoro` or `qwen3-tts` for the family. A GGUF can have purpose `inference` or `design`. For a `training` package use format `safetensors` and follow the `qwen-base-bf16` example in the bundled catalog. Its `filename` names the local directory. Each entry in `files` supplies a relative filename, size and SHA-256. The package size is the sum of file sizes. The trainer still requires a compatible Qwen 0.6B Base snapshot.

User packages go under `catalog/ID/` in model storage. Pass the path printed by `models download` to `voices create --model` or `voices train --base` for custom packages. Editing the catalog leaves installed assets and registrations intact. Home migration copies the user catalog and leaves the original in place.

## Storage and unattended setup

Pass setup options to the release installer after `bash -s --`, or to the executable as shown below. These examples are separate installation choices.

```sh
kirika setup --models-dir /mnt/data/AI/models
kirika setup --model /mnt/data/AI/models/higgs-audio-v3-tts-4b-q8_0.gguf
kirika setup --home /mnt/data/kirika-app --models-dir /mnt/data/AI/models
kirika setup --home /mnt/data/kirika-app --portable
kirika setup client --server desktop:8765 --token-file "$HOME/desktop.token" --yes
kirika setup headless --backend vulkan --yes
```

Use `--yes` to accept setup defaults and required downloads without prompts. Opt in to `--with-import` for [recording analysis](voices.md#import-recordings), `--systemd` for startup at login, and `--codex` or `--claude` for [MCP registration and the kirika-mcp skill](agents.md). The installer leaves existing unrelated executables, shortcuts and registrations in place. Install missing system packages separately.

| Choice | Storage behavior |
| --- | --- |
| Default | Uses [XDG directories](#file-locations). Workers and models live under `~/.local/share/kirika/`. |
| `--models-dir DIR` | Store models and training snapshots separately. A pre-existing custom directory is treated as shared. |
| `--model FILE` | Read an existing GGUF in place. Kirika leaves the original file alone. |
| `--home DIR` | Keep the executable, configuration, voices, engines, import tools, models, logs, cache and state under one private directory. Use a dedicated location outside the checkout. |
| `--portable --home DIR` | Also skip the command shortcut, shell completions, systemd, MCP registrations and agent skills. Run `DIR/bin/kirika` directly. Temporary worker sockets still use the OS runtime directory. |

The installed executable discovers its custom home when invoked through a shortcut or agent. Explicit flags take priority over `KIRIKA_HOME`, `KIRIKA_MODEL` and `KIRIKA_MODELS_DIR`, followed by saved settings and defaults. Use absolute paths in environment variables. Run `kirika paths` or `kirika paths --json` to check the effective locations. Use real directories without symlink components for managed paths.

## File locations

| Default location | Contents |
| --- | --- |
| `~/.config/kirika/config.toml` | Worker and model paths, `model_family`, `backend`, device selection, `voice_dir`, `qwen_speaker`, `languages`, `kokoro_voice` and `kokoro_voices` |
| `~/.config/kirika/models.toml` | Optional [model catalog additions](#add-packages-without-rebuilding) |
| `~/.config/kirika/client.json` | Saved HTTP server address, private token file path and playback destination for the CLI and MCP |
| `~/.config/kirika/token` | Private HTTP bearer token, mode `0600` |
| `~/.local/share/kirika/voices/<name>/` | Matching `reference.wav` and `reference.txt` for each voice |
| `~/.cache/kirika/errors/` | Spoken prompts keyed by model identity, reference or preset, and prompt set |
| `~/.local/state/kirika/errors.log` | Redacted diagnostics, also written to stderr. One previous file is retained at 1 MiB. |
| `~/.local/state/kirika/service.log` | On-demand service output. Kirika checks the size at startup and every 30 seconds. At 1 MiB or more it saves the last 1 MiB as `service.log.1` and clears the current log. |

The corresponding XDG variables are `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_CACHE_HOME` and `XDG_STATE_HOME`. Keep credentials, recordings and transcripts outside version control.

## Diagnose setup and voice references

```sh
kirika doctor remote --json
kirika doctor local
kirika doctor local --headless
kirika voices inspect assistant --json
kirika voices preview assistant --emotion happy
```

`doctor` checks the effective server address, credentials and playback readiness. The desktop build also checks local model, worker, voice library and audio setup. Use `doctor local` to check a desktop without a running service, `doctor local --headless` to skip the desktop sink check, or `doctor remote` to check the client route. Diagnostic failures produce a nonzero exit status.

`voices inspect` is a local desktop command. Omit the voice name to inspect the default. Its JSON includes reference details, transcripts and import metadata, which can contain private paths or speech. `voices preview` plays an installed recording through PipeWire without synthesizing speech. Add `--emotion happy` or another installed expressive reference to preview that recording.

## Service startup

Choose a mode in the setup wizard or use `kirika setup --startup MODE`. Setup keeps the existing mode when you omit the option and accept the prompt default.

| Mode | Behavior |
| --- | --- |
| `on-demand` (default) | The first [local MCP tool call](agents.md#on-demand-startup) launches one shared service. After 15 idle minutes the worker unloads. No systemd required. |
| `login` | Install and enable the systemd user unit. Equivalent to `--systemd`. |
| `manual` | Start `kirika serve` yourself. MCP only connects to an existing server. |

CLI commands such as `kirika status` and `kirika notify` require a running service in all modes. Before changing modes or updating a model, run `kirika shutdown` for an on-demand service or press Ctrl+C in a foreground server. Switching away from login mode through setup disables and removes Kirika’s managed user unit.

## Optional systemd startup

Choose startup at login in the wizard or run `kirika setup --systemd`.

**Manual installation only.** Initialize Kirika and check foreground playback first. Stop the foreground process with Ctrl+C. Run the following commands from the repository root as your desktop user, without sudo. The [user unit](../systemd/kirika.service) runs `kirika serve` with your saved backend and default port. The agents continue to launch their own adapters.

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

To [listen on all IPv4 interfaces](remote.md#listen-on-all-ipv4-interfaces) under systemd, run `systemctl --user edit kirika.service`, save this override and run `systemctl --user restart kirika.service`. The empty line for `ExecStart` clears the original command.

```ini
[Service]
ExecStart=
ExecStart=%h/.local/bin/kirika serve --bind 0.0.0.0
```

For a setup-managed installation, use `kirika setup --startup manual` or `kirika setup --startup on-demand`. For a manually installed unit, to [disable login startup](https://www.freedesktop.org/software/systemd/man/latest/systemctl.html) and return to the foreground workflow, run

```sh
systemctl --user disable --now kirika.service
./target/release/kirika serve
```

## Maintenance and removal

After rebuilding Kirika, stop any manually started server and run `./target/release/kirika setup --yes` for your existing installation. Setup upgrades managed workers for the selected backend to [audio.cpp 0.9.9](https://github.com/0xShug0/audio.cpp/releases/tag/v0.9.9) and reuses your model. If you supplied `--engine`, update that worker yourself.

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

- **Default removal** removes the installed executable, workers, import tools, managed cache, partial downloads, unmodified completion scripts and skills, and installer-created integrations. It keeps weights, settings, credentials, logs and voices for reinstall.
- **`--remove-models`** also removes weights downloaded into private storage.
- **`--purge`** additionally removes tracked personal files. Voice references require a second confirmation. For unattended purge with voices use `--purge --yes --confirm-voices`. Add `--dry-run` to preview any mode.

Kirika uses a private `installation.json` in its state directory to track ownership. It leaves unrelated files, shared models, original recordings, system packages and changed files in place. Missing or invalid records block automatic removal. Keep the record if you plan to reinstall or remove retained files later. After default removal, use a fresh binary with the same `--home` or XDG settings to run another removal command.
