# Speech notifications

## Run the HTTP service

Complete [setup](setup.md) once. For a [manual installation](manual-install.md), replace `kirika` with `./target/release/kirika` in the examples. Start the server as the desktop user who owns the PipeWire session. For a server without an audio device, use [`serve --headless`](remote.md#choose-where-to-listen).

```sh
kirika serve
```

In a second terminal, run `kirika status`. Wait for `"ready":true` and check that `mode` is `live`. The server warms up the model, checks the spoken error cache and tests the audio output silently. The readiness response includes a separate availability flag for each playback destination.

If `audio` is `unavailable`, run `wpctl inspect @DEFAULT_AUDIO_SINK@` as the user running Kirika. When an MCP host omits both `PIPEWIRE_RUNTIME_DIR` and `XDG_RUNTIME_DIR`, Kirika looks for PipeWire in `/run/user/<uid>`. For a custom session, set `PIPEWIRE_RUNTIME_DIR` in the environment that starts Kirika.

Kokoro [selects a voice by language](setup.md#choose-speech-languages). Qwen3-TTS uses `--language` to guide speech in the selected voice. The examples below use Higgs, which supports mixing languages. For all models, `--language` also selects optional [pronunciation rules](#delivery-profiles-and-pronunciation).

```sh
kirika notify 'The build finished.'
kirika notify 'Збірку завершено.'
kirika notify 'テストが12件すべて成功しました。'
kirika notify 'API のビルドが完了しました。'
```

**Use `notify` while the service is running.** In the full desktop build, plain [`speak`](#run-standalone-speech) loads its own worker and requires the server to be stopped. Kirika holds a per-user lock to prevent a second worker from competing for memory.

The server handles one job at a time and starts playing as soon as the first audio is ready. By default, 16 more jobs can wait. Set the limit with `serve --queue-capacity 32`. Ctrl+C or SIGTERM stops playback and clears pending jobs, history and retry keys.

## Manage notifications

```sh
kirika notify --wait 'The release is ready.'
kirika notify --priority urgent --expires-in 60s --group build 'The build needs attention.'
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

## Release worker memory between notifications

[On-demand MCP startup](agents.md#on-demand-startup) uses a 15-minute idle timeout by default. For the same behavior in a foreground server, run `kirika serve --idle-unload 15m` to stop the inference worker after 15 minutes without work. The server reports `"model":"idle"`, remains available for new requests, and reloads the model on demand. Run `kirika warmup` to reload it and wait for readiness. Foreground and login services keep the model resident unless you set `--idle-unload`.

## Voices and delivery

Run `kirika voices list` to see [available voices](voices.md#custom-voices). On desktop, use `kirika voices list --remote` to see exactly what the running service offers. In a terminal, Kirika marks the default voice with ★, groups voices by model, source and language when available, and explains why any presets are unavailable. Piping or redirecting the command produces compact JSON. Use `kirika voices list --json` for indented JSON or `kirika voices list --plain | less` to page through the formatted catalog.

**Kokoro** defaults to `af_heart`. Its JSON includes `languages` (voice IDs to language codes), `language_voices` (configured defaults) and `unavailable` when presets lack resources. Check a single preset locally with `kirika voices inspect jf_alpha --json`. Use `kirika notify --voice af_bella "Tests passed."` or `kirika notify --voice jf_alpha "テストが完了しました。"`. Stop the service before changing the persisted default with `kirika voices default af_bella`.

**Qwen3-TTS Base** uses the [same imported voices as Higgs](voices.md#use-a-reference-with-qwen3-tts). Try `kirika notify --voice assistant --language ja 'テストが完了しました。'`. Each trained export has its own speaker. [Register additional models](voices.md#use-several-models-together) to use trained speakers, Qwen built-ins and Kokoro presets in the same service. Voice names are case-sensitive.

Qwen Base accepts [emotions with matching recordings](voices.md#how-kirika-selects-a-reference), including those inherited from profiles. A missing or unmapped expression returns an unsupported control error. An instruction-capable [packaged Qwen speaker](voices.md#packaged-speakers) can use emotion instructions when enabled. Kokoro and ordinary packaged speakers reject emotion requests. Sound effects, style, pitch and speed require Higgs. Volume, pronunciation and queue settings work across models.

Check [`voice_capabilities` in MCP](agents.md#ask-for-an-emotion) or [`GET /v1/voices/capabilities`](http.md#check-voice-capabilities) for the exact control values accepted by a voice before sending a notification.

**Higgs** starts with `test`. After [adding a second voice](voices.md#add-a-named-voice), you might see this in the terminal.

```text
Default voice: test

Voices
  kirika  test
```

Use the names exactly as listed. The same optional settings work with MCP `speak`, HTTP `POST /v1/speak` and the corresponding `notify` flags in both CLI builds. Explicit settings take precedence over [profile settings](#delivery-profiles-and-pronunciation). The server uses its default voice when neither the request nor the profile selects one.

```sh
kirika notify --voice kirika --emotion elation --sfx laughter 'All tests passed!'
kirika notify --voice test --style whispering --speed slow --pitch low 'One more thing.'
```

| Field | Accepted values |
| --- | --- |
| `voice` | One name from `list_voices` or `kirika voices list` |
| `emotion` | `elation`, `amusement`, `enthusiasm`, `determination`, `pride`, `contentment`, `affection`, `relief`, `contemplation`, `confusion`, `surprise`, `awe`, `longing`, `arousal`, `anger`, `fear`, `disgust`, `bitterness`, `sadness`, `shame`, `helplessness` |
| `sfx` | `cough`, `laughter`, `crying`, `screaming`, `burping`, `humming`, `sigh`, `sniff`, `sneeze` |
| `style` | `singing`, `shouting`, `whispering` |
| `speed` | `very_slow`, `slow`, `fast`, `very_fast` |
| `pitch` | `low`, `high` |
| `volume` | Integer percent from 0 to 200. Default 100. |
| `profile` | Configured profile name |
| `language` | Qwen synthesis, Kokoro voice selection and pronunciation dictionary tag such as `ja` or `en-US` |
| `priority` | `normal` (default), `urgent` |
| `expires_in` | Integer seconds from 1 to 31,536,000 in HTTP and MCP. CLI flag `--expires-in`. |
| `group` | Identifier for replacing a pending notification at the same destination |

Keep `text` plain. Kirika generates the [Higgs control tags](https://huggingface.co/bosonai/higgs-tts-3-4b/blob/main/PROMPTING.md) internally and rejects raw tags. `sfx` adds a single vocal cue at the start, including the matching sound word, so leave “Haha” or “Ahem” out of the text. For a long notification, Kirika repeats the delivery settings on each segment and adds the cue only to the first. These settings guide synthesis. Their strength varies by voice and wording.

### Delivery profiles and pronunciation

This example uses Higgs. For Kokoro, omit `emotion` and `speed`, and replace `test` with a Kokoro voice such as `af_heart`.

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
kirika notify --profile success --language en --volume 70 'The API build passed.'
```

Profiles can set `voice`, `emotion`, `sfx`, `style`, `speed`, `pitch` and `volume`. The profile-only value `concern` maps to `contemplation`. Volume comes from the request, the profile, the top-level setting or 100, in that order. `kirika queue` and `kirika status` report the configured profile names.

Pronunciation replacements match whole, case-sensitive tokens, including terms like `C++`. The requested language tag matches its table case-insensitively. For the same token, the language table takes precedence over the global one. With no matching language table, only global rules apply.

### Quiet hours

`[quiet_hours]` uses the server’s local clock, with an inclusive start and exclusive end. Times use 24-hour `HH:MM` and can cross midnight. During the interval, the server suppresses normal notifications. Urgent notifications and silent WAV exports can proceed. Manual mute still silences urgent notifications.

## Export a WAV without playback

```sh
kirika notify --output build.wav 'The build passed.'
```

Both CLI builds can save a 24 kHz mono WAV from the server without playing it. Use a new filename. Kirika publishes the file only after a successful stream. The export works with a headless or muted server and requires no local PipeWire. An idempotent retry returns the previous job without resending its audio. The CLI reports `audio_not_replayed` and leaves the destination untouched.

## Run standalone speech

Stop the service first. Run these commands as the desktop user on a machine with the full build. Each `speak` invocation loads the model once, speaks and exits. Use `--output` with a new filename to save audio silently.

```sh
kirika speak 'All twelve tests passed.'
kirika speak --backend cuda 'テストが12件すべて成功しました。' --output example.wav
kirika speak --backend vulkan 'All twelve tests passed.'
```
