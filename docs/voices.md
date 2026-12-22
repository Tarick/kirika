# Custom Higgs voices

For built-in Kokoro voices and speech settings, see [voices and delivery](notifications.md#voices-and-delivery).

Higgs uses **zero-shot voice cloning**. The first `init --voice test` generates a synthetic recording and stores it with the script. Each voice has a base reference pair and can have optional emotion references. Kirika configures [audio.cpp voice presets](https://github.com/0xShug0/audio.cpp/blob/v0.9.8-mr3-acemusic/app/server/README.md#voices) once at startup. Switching voices between notifications reuses the same worker and model weights.

The commands below use the installed `kirika`. For a source build, substitute `./target/release/kirika`. See [file locations](setup.md#file-locations) for the default voice library and configuration paths.

## Add a named voice

On the desktop, stop `kirika serve` before changing the library. Choose a case-sensitive name of 1–64 ASCII letters, digits, underscores or hyphens, starting with a letter or digit.

**To generate another synthetic voice**, run these commands after the first installation.

```sh
kirika init --voice kirika --seed 77
kirika init --voice test
```

The first command creates `kirika` and makes it the default. The second restores `test` as the default and keeps both voices available. Skip the second command to keep `kirika` as the default. `init` reuses an existing pair regardless of seed.

**To use your own reference**, create a new directory for the voice and place both files in it before running `init`. The WAV must be non-silent 24 kHz mono PCM16 lasting 1–60 seconds. Its UTF-8 plain-text transcript should match the words spoken. Before using a human recording, review [Boson’s license](https://huggingface.co/bosonai/higgs-tts-3-4b/blob/main/LICENSE), obtain the speaker’s explicit, verifiable consent and confirm your rights to the recording.

```sh
voices="${XDG_DATA_HOME:-$HOME/.local/share}/kirika/voices"
mkdir -m 700 "$voices/assistant" &&
  install -m 600 /path/to/sample.wav "$voices/assistant/reference.wav" &&
  install -m 600 /path/to/transcript.txt "$voices/assistant/reference.txt"
```

Run `kirika init --voice assistant` only if you want to make it the default. Start `serve` again, then check `kirika list-voices` in another terminal. Every valid voice in this directory is available to authenticated clients. Store backups outside the library.

## Import recordings

Use **one speaker per import**. Kirika does not separate speakers or remove backing music. Choose clear recordings, check your rights and obtain the speaker’s explicit, verifiable consent under [Boson’s license](https://huggingface.co/bosonai/higgs-tts-3-4b/blob/main/LICENSE).

If you selected `--with-import` during setup, skip the tool installation. Otherwise run the one-time [setup script](../scripts/setup-import.sh) from the repository root on the desktop. It supports Linux x86-64 and ARM64 and needs FFmpeg, curl, tar with gzip and bzip2, and sha256sum. It downloads a checksum-verified CPU build of [ONNX Runtime](https://github.com/microsoft/onnxruntime/releases/tag/v1.32.0) and the [Silero VAD](https://github.com/snakers4/silero-vad/tree/v5.1.2) and [SenseVoiceSmall](https://k2-fsa.github.io/sherpa/onnx/sense-voice/pretrained.html) models.

**Upgrading an existing importer?** Run setup again in the same tools directory. It reuses verified models and installs the native runtime. Existing voices need no conversion. If you reimport a recording, confidence scores and individual transcribed words may differ.

```sh
cargo build --release --locked
./scripts/setup-import.sh
```

The Rust importer uses FFmpeg to decode media and loads ONNX Runtime only during `import-voice`. Once set up, imports run offline on the CPU without a GPU, a Higgs installation or a previous `init`. Speech playback still requires the [desktop setup](setup.md).

Stop `kirika serve` before importing. Choose a new [voice name](#add-a-named-voice). Run **one** of the following examples.

```sh
kirika import-voice --name assistant --source ./recordings
kirika import-voice --name assistant --source greeting.wav --source replies.flac
kirika import-voice --name assistant --source interview.mkv --audio-stream 1 --language ja
```

- Directories are scanned recursively, skipping symlinks, hidden entries and unrelated extensions. Common inputs include WAV, AIFF, MP3, AAC, M4A, FLAC, Ogg, Opus, WMA, MP4, MKV, MOV, WebM, AVI and MPEG-TS. Explicit files are probed regardless of extension. Codec support depends on the installed FFmpeg build.
- The first audio stream is used by default. `--audio-stream 1` selects the second audio stream. The selection applies to all inputs.
- `--language` guides transcription of the imported recordings only. It defaults to `auto` and accepts `en`, `ja`, `zh`, `yue` or `ko`.
- Setup defaults to `${XDG_DATA_HOME:-$HOME/.local/share}/kirika/import`. For a project-local installation, run `./scripts/setup-import.sh .local/import` and add `--tools-dir .local/import` to each import. Use a trusted tools directory because Kirika loads its native ONNX Runtime library.
- Invalid recordings are reported on stderr and skipped. Kirika discards candidates from any file whose decoder fails, including a failure near the end of the file. If no usable speech remains, the command fails without installing a voice. A successful import prints a JSON summary. It leaves the original recordings, existing voices and default voice unchanged.

### How Kirika selects a reference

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
kirika speak --voice assistant --emotion elation 'All twelve tests passed!'
```

Run `kirika init --voice assistant` only to make the imported voice the default. Restart the server and check `kirika list-voices`. Clients see one public name per voice. Only the desktop needs the reference files.

## Preview a recording

Use `kirika inspect-voice assistant --preview` to hear the base recording without synthesizing speech. Add `--emotion happy` to hear that reference if available. See [diagnostics](setup.md#diagnose-setup-and-voice-references) for details.

## Recover a voice

Back up the entire voice directory, including any emotion subdirectories and `metadata.json`. An incomplete default voice prevents startup. Kirika skips invalid additional voices and ignores symlinked directories during discovery. Use regular files for each pair. To repair a voice, stop Kirika, restore the matching pair and restart `serve`. An **absent directory** lets `init` generate a new synthetic voice.

Existing configurations retain their default `voice_dir`. Its directory name identifies the voice, with `default` as a fallback for legacy names outside the naming rules. The configured default takes precedence over a library entry of the same name. Each default reference pair gets its own error cache. Startup checks the cache and regenerates missing or invalid clips.

The CLI passes the voice presets to the worker through a private settings file and receives PCM16 over a Unix socket. Ctrl+C cancels standalone speech. On Linux, if Kirika dies abruptly, the kernel terminates its child processes. The next worker launch with the same profile and runtime directory clears any leftover `worker.sock` and `worker.json` before starting. An idle worker failure triggers automatic recovery within a running server. If the CLI itself exits, start it again with `kirika serve`.
