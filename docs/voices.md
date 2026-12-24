# Custom voices

For built-in Kokoro voices and speech settings, see [voices and delivery](notifications.md#voices-and-delivery).

**Higgs and Qwen3-TTS Base** use the same recordings for zero-shot voice cloning. If you already imported a Higgs voice, you can [use it with Qwen](#use-a-reference-with-qwen3-tts) immediately. Kirika configures [audio.cpp voice presets](https://github.com/0xShug0/audio.cpp/blob/v0.9.8-mr3-acemusic/app/server/README.md#voices) at startup. Switching references between notifications reuses the worker and model weights.

Higgs can also create a synthetic reference and use separate recordings for emotions. Qwen uses the base recording and transcript. For a Qwen model that can speak without the original recordings, [fit and export a speaker](#train-and-export-a-qwen-speaker).

The commands below use the installed `kirika`. For a source build, substitute `./target/release/kirika`. See [file locations](setup.md#file-locations) for the default voice library and configuration paths.

| Command | Where it works |
| --- | --- |
| `kirika voices list` or `kirika voices list --json` | Either build, against a running server |
| `kirika voices inspect assistant --json` | Desktop, reads local voice details |
| `kirika voices preview assistant` | Desktop, plays the local reference |
| `kirika voices default assistant` | Desktop, selects an existing voice and tests it before saving |
| `kirika voices import assistant --source ./recordings` | Desktop, creates a reference from one speaker |
| `kirika voices train assistant` and `kirika voices export assistant` | Desktop, Qwen embedding fitting, [supervised fine-tuning](#full-supervised-fine-tuning) and conversion |

Stop the server before changing the default, importing, training or exporting. The older `import-voice --name NAME` and `inspect-voice NAME` commands remain available. MCP clients still use `list_voices`.

## Add a named voice

On the desktop, stop `kirika serve` before changing the library. Choose a case-sensitive name of 1–64 ASCII letters, digits, underscores or hyphens, starting with a letter or digit.

**To generate another synthetic Higgs voice**, run these commands after the first installation.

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

Run `kirika voices default assistant` only if you want to make it the default. Start `serve` again, then check `kirika voices list` in another terminal. Every valid reference in this directory is available to authenticated clients while using Higgs or Qwen Base. Store backups outside the library.

## Import recordings

Use **one speaker per import**. Kirika does not separate speakers or remove backing music. Choose clear recordings, check your rights and obtain the speaker’s explicit, verifiable consent under [Boson’s license](https://huggingface.co/bosonai/higgs-tts-3-4b/blob/main/LICENSE).

If you selected `--with-import` during setup, skip the tool installation. Otherwise run the one-time [setup script](../scripts/setup-import.sh) from the repository root on the desktop. It supports Linux x86-64 and ARM64 and needs FFmpeg, curl, tar with gzip and bzip2, and sha256sum. It downloads a checksum-verified CPU build of [ONNX Runtime](https://github.com/microsoft/onnxruntime/releases/tag/v1.32.0) and the [Silero VAD](https://github.com/snakers4/silero-vad/tree/v5.1.2) and [SenseVoiceSmall](https://k2-fsa.github.io/sherpa/onnx/sense-voice/pretrained.html) models.

**Upgrading an existing importer?** Run setup again in the same tools directory. It reuses verified models and installs the native runtime. Existing voices need no conversion. If you reimport a recording, confidence scores and individual transcribed words may differ.

```sh
cargo build --release --locked
./scripts/setup-import.sh
```

The Rust importer uses FFmpeg to decode media and loads ONNX Runtime only during `voices import`. Once set up, imports run offline on the CPU without a GPU, a speech model or a previous `init`. Speech playback still requires the [desktop setup](setup.md).

Stop `kirika serve` before importing. Choose a new [voice name](#add-a-named-voice). Run **one** of the following examples.

```sh
kirika voices import assistant --source ./recordings --keep-dataset
kirika voices import assistant --source greeting.wav --source replies.flac
kirika voices import assistant --source interview.mkv --audio-stream 1 --language ja
```

- Directories are scanned recursively, skipping symlinks, hidden entries and unrelated extensions. Common inputs include WAV, AIFF, MP3, AAC, M4A, FLAC, Ogg, Opus, WMA, MP4, MKV, MOV, WebM, AVI and MPEG-TS. Explicit files are probed regardless of extension. Codec support depends on the installed FFmpeg build.
- The first audio stream is used by default. `--audio-stream 1` selects the second audio stream. The selection applies to all inputs.
- `--language` guides transcription of the imported recordings only. It defaults to `auto` and accepts `en`, `ja`, `zh`, `yue` or `ko`.
- `--keep-dataset` retains every accepted segment for training in `dataset/` along with `train.jsonl`. By default Kirika keeps only the selected references and metadata. To train from an earlier import without a dataset, reimport the originals under a fresh name with this flag.
- For voices imported into a managed installation, `repair` accepts edits to `dataset/train.jsonl` and `setup --move-home` copies the edited rows. Keep the numbered WAVs intact and remove unwanted rows from the file. A purge preserves a modified transcript but can still remove the recordings, so back up the whole dataset first.
- If an import would bring the installation record to 16 MiB or more, Kirika stops before installing the voice. Retry with fewer recordings or omit `--keep-dataset`.
- Setup defaults to `${XDG_DATA_HOME:-$HOME/.local/share}/kirika/import`. For a project-local installation, run `./scripts/setup-import.sh .local/import` and add `--tools-dir .local/import` to each import. Use a trusted tools directory because Kirika loads its native ONNX Runtime library.
- Invalid recordings are reported on stderr and skipped. Kirika discards candidates from any file whose decoder fails, including a failure near the end of the file. If no usable speech remains, the command fails without installing a voice. A successful import prints a JSON summary. It leaves the original recordings, existing voices and default voice unchanged.

### How Kirika selects a reference

Kirika splits speech at pauses, limits continuous segments to 20 seconds and rejects silent, heavily clipped, non-speech or untranscribable segments and clips shorter than one second. It keeps the highest-scoring candidate for each detected emotion. Ranking favors strong emotion and transcription scores, a high fraction of speech, 8–15 seconds of audio and little clipping. A neutral clip becomes the base when available. Otherwise the highest-scoring clip becomes the base. Uncertain detections can serve as a base only.

Each selected clip is saved as a 24 kHz mono PCM16 `reference.wav` with a UTF-8 `reference.txt`. The base is at the voice root. Expressive references live under `emotions/<label>/`. With Higgs, standalone, HTTP and MCP speech automatically use the matching pair while retaining the requested delivery tag.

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

The emotion example requires Higgs. To change the default on an existing reference-based installation, run `kirika voices default assistant`. Restart the server and check `kirika voices list`. Clients see one public name per voice. Only the desktop needs the reference files.

## Preview a recording

Use `kirika voices preview assistant` to hear the base recording without synthesizing speech. Add `--emotion happy` to hear that reference if available. See [diagnostics](setup.md#diagnose-setup-and-voice-references) for details.

## Use a reference with Qwen3-TTS

After [importing a voice](#import-recordings) or choosing an existing Higgs reference, select Qwen explicitly. You can use a single reference in both languages.

```sh
kirika setup --model-family qwen3-tts --backend cpu --voice assistant --languages en,ja
kirika speak --language en --voice assistant --output english.wav 'All tests passed.'
kirika speak --language ja --voice assistant --output japanese.wav 'すべてのテストが成功しました。'
```

These examples use standalone speech with the server stopped. For a running server, add `--http`. Choose `--languages en` or `--languages ja` to limit setup checks. Qwen loads the same multilingual weights in all three cases. Use `--language` on individual requests to specify the spoken language.

For an existing [audio.cpp installation](manual-install.md), use `kirika init --engine /path/to/audiocpp_server --model /path/to/base.gguf --voice assistant --backend cpu --languages en,ja`. Use a Qwen3-TTS **Base** GGUF for reference cloning.

## Train and export a Qwen speaker

Choose a method for the same imported dataset. Use the same method for training and export. The two methods have separate output directories and can coexist.

| Method | What changes | Training hardware |
| --- | --- | --- |
| `--method embedding` (default) | Fits one speaker vector from retained recordings. The multilingual model stays frozen and transcripts do not drive learning. | CPU, built into Kirika |
| `--method full` | Uses paired transcripts and speech to update the text projection, embeddings, talker, acoustic code predictor and output heads. | CPU or CUDA with the optional Rust trainer |

1. Import a single speaker with `--keep-dataset` and review the clips. Each row of `dataset/train.jsonl` names a numbered WAV in that directory, its transcript and the shared `../reference.wav`. Remove rows for unwanted clips and correct transcription errors. Full training uses those words as inputs. The original reference pair remains available to both Higgs and Qwen Base.
2. Obtain the original [0.6B Base snapshot](https://huggingface.co/Qwen/Qwen3-TTS-12Hz-0.6B-Base/tree/5d83992436eae1d760afd27aff78a71d676296fc) once. Training reads BF16 safetensors, tokenizer files and configuration. The inference GGUF alone is insufficient. Allow about 2.5 GB for the snapshot, then about 2.5 GB for each checkpoint and 1.7 GB for each Q8 export, plus recordings and temporary space.
3. Use the managed CPU installation above for the converter, or provide a trusted [audio.cpp converter](https://github.com/0xShug0/audio.cpp/releases/tag/v0.9.8-mr3-acemusic) with `--converter /path/to/audiocpp_gguf`. Keep the matching model specs and shared libraries beside it. Kirika also checks for `audiocpp_gguf` on `PATH`.

For example, with Git LFS installed, download the tested revision into a new directory.

```sh
base="$PWD/Qwen3-TTS-12Hz-0.6B-Base"
GIT_LFS_SKIP_SMUDGE=1 git clone https://huggingface.co/Qwen/Qwen3-TTS-12Hz-0.6B-Base "$base"
GIT_LFS_SKIP_SMUDGE=1 git -C "$base" checkout 5d83992436eae1d760afd27aff78a71d676296fc
git -C "$base" lfs pull
```

If you have the snapshot already, set `base` to its directory. Without `--base`, Kirika looks under the application data directory in `models/Qwen3-TTS-12Hz-0.6B-Base`. Stop the server before either workflow. Training and export run offline and leave the active configuration unchanged.

### Full supervised fine-tuning

Build the [Rust trainer](../trainer/) once on the training host. It uses the LibTorch C++ runtime through Rust bindings. No Python environment is needed. A machine running only the exported model needs neither LibTorch nor the trainer.

For Linux x86-64 CPU, run the following from the repository root with a C++17 compiler, Rust, curl and unzip. Use a fresh destination for the archive. Skip the download and extraction if you already have LibTorch 2.9.0.

```sh
mkdir -p .local
curl -fL --retry 3 'https://download.pytorch.org/libtorch/cpu/libtorch-shared-with-deps-2.9.0%2Bcpu.zip' -o .local/libtorch.zip
echo '22de42abde933be46ce843467930bd0190b72271bfa2c11f84db95591a9834f1  .local/libtorch.zip' | sha256sum -c - &&
  unzip -n .local/libtorch.zip -d .local
export LIBTORCH="$PWD/.local/libtorch"
cargo build --release --locked --manifest-path trainer/Cargo.toml
```

The trainer records the absolute path to `$LIBTORCH/lib` when built. Keep that directory in place. For NVIDIA training, point `LIBTORCH` at a CUDA-enabled [LibTorch](https://pytorch.org/get-started/locally/) 2.9.0 installation before building and use `--train-device cuda`. CUDA selects the first visible device. An unavailable CUDA device fails the job. CPU is the default.

```sh
kirika voices train assistant --method full --base "$base" \
  --trainer "$PWD/trainer/target/release/kirika-qwen-train" \
  --train-device cpu --epochs 3 --learning-rate 0.000002
kirika voices export assistant --method full --quant q8_0
```

You can omit `--trainer` when `kirika-qwen-train` is on `PATH`. Budget for the training process separately from inference. A two-step CPU smoke test using one short synthetic clip peaked at about 17.3 GiB of resident memory. Longer clips require more memory. Allow at least 5 GB of free disk space during training in addition to the original snapshot, dataset and toolchain.

The trainer encodes each clip once, then shuffles the dataset each epoch. Each optimizer step uses one clip. Following [Qwen's single-speaker training workflow](https://github.com/QwenLM/Qwen3-TTS/tree/main/finetuning), the audio tokenizer and speaker encoder stay fixed. The trainer combines the first codebook loss with 0.3 times the loss for the remaining 15 codebooks, clips the gradient norm at 1 and uses AdamW with FP32 weights. It saves the final weights in BF16. Kirika checks for weight changes in both transformer stacks before publishing the checkpoint.

Progress goes to stderr. The JSON result and `trained/qwen3-tts-0.6b-full/manifest.json` include step count and the first and last training losses. These are individual training examples, so compare speech on held-out sentences before deploying. The final checkpoint has no optimizer state for resuming a run.

### Fit a speaker embedding

```sh
kirika voices train assistant --model qwen3-tts-0.6b --base "$base" --epochs 3
kirika voices export assistant --quant q8_0
```

`--epochs` controls the number of robust averaging iterations after encoding each clip once. Outliers receive less weight. A single clip yields its own speaker embedding.

### Deploy a trained model

Both methods support `q8_0` (default), `q4_k` and `f16`. Each command refuses to overwrite an existing result. Use a new voice name for another training run. If you train on another machine, copy only the exported GGUF to the speech host.

Export prints the absolute model path and speaker name. To activate the exported model after CPU setup, use those values with `init`. This example uses the full checkpoint and default XDG layout. For embedding fitting use the `qwen3-tts-0.6b` directory.

```sh
voice="${XDG_DATA_HOME:-$HOME/.local/share}/kirika/voices/assistant"
kirika init --model "$voice/trained/qwen3-tts-0.6b-full/model-q8_0.gguf" \
  --speaker assistant --backend cpu --languages en,ja
kirika speak --language ja --output sample.wav 'おはようございます。'
```

This CustomVoice model exposes one speaker. The GGUF contains the speaker identity and can be used without the dataset or original recordings. Treat it as private. To switch between several reference voices again, repeat the Qwen Base setup command with `--voice assistant`.

## Recover a voice

Back up the entire voice directory, including any emotion subdirectories, datasets, trained models and `metadata.json`. An incomplete default reference prevents startup. Kirika skips invalid additional voices and ignores symlinked directories during discovery. Use regular files for each pair. To repair a voice, stop Kirika, restore the matching pair and restart `serve`. With Higgs an **absent directory** lets `init` generate a new synthetic voice.

Existing configurations retain their default `voice_dir`. Its directory name identifies the voice, with `default` as a fallback for legacy names outside the naming rules. The configured default takes precedence over a library entry of the same name. Each default reference pair gets its own error cache. Startup checks the cache and regenerates missing or invalid clips.

The CLI passes the voice presets to the worker through a private settings file and receives PCM16 over a Unix socket. Ctrl+C cancels standalone speech. On Linux, if Kirika dies abruptly, the kernel terminates its child processes. The next worker launch with the same profile and runtime directory clears any leftover `worker.sock` and `worker.json` before starting. An idle worker failure triggers automatic recovery within a running server. If the CLI itself exits, start it again with `kirika serve`.
