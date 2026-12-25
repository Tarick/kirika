# Custom voices

For built-in Kokoro voices and speech settings, see [voices and delivery](notifications.md#voices-and-delivery).

**Higgs and Qwen3-TTS Base** use the same recordings for zero-shot voice cloning. If you already imported a Higgs voice, you can [use it with Qwen](#use-a-reference-with-qwen3-tts) immediately. Kirika configures [audio.cpp voice presets](https://github.com/0xShug0/audio.cpp/blob/v0.9.9/app/server/README.md#voices) at startup. Switching references between notifications reuses the worker and model weights.

Both models can select [emotional references](#how-kirika-selects-a-reference). Higgs also applies delivery tags. You can [design a speaker from a description](#design-a-voice) or [fill missing expressions](#fill-missing-expressions) without changing the active model. For a Qwen model that can speak without the original recordings, [fit and export a speaker](#train-and-export-a-qwen-speaker).

The commands below use the installed `kirika`. For a source build, substitute `./target/release/kirika`. See [file locations](setup.md#file-locations) for the default voice library and configuration paths.

| Command | Where it works |
| --- | --- |
| `kirika voices list` or `kirika voices list --json` | Desktop reads local configuration by default. Client-only always queries the service. |
| `kirika voices inspect assistant --json` | Desktop, reads local voice details |
| `kirika voices preview assistant` | Desktop, plays the local reference |
| `kirika voices default assistant` | Desktop, selects an existing voice and tests it before saving |
| `kirika voices import assistant --source ./recordings` | Desktop, creates a reference from one speaker |
| `kirika voices create kirika --designer higgs --seed 77` | Desktop, generates a neutral reference using Higgs |
| `kirika voices create assistant --description "A soft, warm narrator" --model design.gguf --emotions available` | Desktop, creates a reference using Qwen VoiceDesign |
| `kirika voices enrich assistant --higgs-model higgs.gguf` | Desktop, generates missing expressions |
| `kirika voices verify assistant` | Desktop, evaluates the references using local models |
| `kirika voices train assistant` and `kirika voices export assistant` | Desktop, Qwen embedding fitting, [supervised fine-tuning](#full-supervised-fine-tuning) and conversion |
| `kirika voices delete assistant --dry-run` | Desktop, [preview removal of a voice or training results](#delete-a-voice-or-retrain-it) |

On desktop, `kirika voices list` works with the service stopped. It switches to HTTP if you pass `--server`, `--port` or `--token-file`, set `KIRIKA_SERVER` or `KIRIKA_TOKEN_FILE`, or save a server or token file with `kirika config`. Connection errors are reported without falling back to local voices.

Use `--local` to ignore saved and environment settings. Use `--remote` to check the running service, including the simulator. MCP's `list_voices` always queries the service, which keeps the catalog it loaded at startup.

Stop the server before changing the default, importing, designing, enriching, verifying, training, exporting or deleting. To inspect the configured default, run `kirika voices inspect` without a name.

## Add a named voice

On the desktop, stop `kirika serve` before changing the library. Choose a case-sensitive name of 1–64 ASCII letters, digits, underscores or hyphens, starting with a letter or digit.

**To generate a synthetic Higgs voice**, use a new name and a seed. A fresh Higgs setup already provides `test` with seed 42. These commands create and preview another voice without changing your default or switching models.

```sh
kirika voices create kirika --designer higgs --seed 77
kirika voices preview kirika
```

Higgs reads a prepared script without a speaker reference. Kirika saves the recording, transcript and seed for reuse by Higgs or Qwen Base. The seed influences the speaker you get. Try another name and seed to compare speakers. Creation refuses to overwrite an existing directory. To select the new voice, run `kirika voices default kirika` using its public name from `kirika voices list --local`.

Higgs creates the neutral reference by default. Add `--emotions all` to generate all six [expressive references](#fill-missing-expressions) before installing the voice. You can also choose a script language and supply a local model.

```sh
kirika voices create narrator --designer higgs --seed 81 --language ja \
  --model /models/higgs.gguf --emotions all
kirika voices inspect narrator --json
```

For Higgs creation, use either `--model` or `--higgs-model` to select the same GGUF for the base and expressions. Otherwise Kirika uses the initial Higgs model, a single registered Higgs model or the built-in package in the configured models directory. With multiple additional Higgs models, specify a path. For control over the speaker's characteristics, use [Qwen VoiceDesign](#design-a-voice).

**To use your own reference**, create a new directory for the voice and place both files in it before selecting the voice. The WAV must be non-silent 24 kHz mono PCM16 lasting 1–60 seconds. Its UTF-8 plain-text transcript should match the words spoken. Before using a human recording, review [Boson’s license](https://huggingface.co/bosonai/higgs-tts-3-4b/blob/main/LICENSE), obtain the speaker’s explicit, verifiable consent and confirm your rights to the recording.

```sh
voices="${XDG_DATA_HOME:-$HOME/.local/share}/kirika/voices"
mkdir -m 700 "$voices/assistant" &&
  install -m 600 /path/to/sample.wav "$voices/assistant/reference.wav" &&
  install -m 600 /path/to/transcript.txt "$voices/assistant/reference.txt"
```

Run `kirika voices default assistant` only if you want to make it the default. Check `kirika voices list --local`, then restart `serve` to pick up the change. Every valid reference in this directory is available to authenticated clients while using Higgs or Qwen Base. Store backups outside the library.

## Import recordings

Use **one speaker per import**. Kirika does not separate speakers or remove backing music. Choose clear recordings, check your rights and obtain the speaker’s explicit, verifiable consent under [Boson’s license](https://huggingface.co/bosonai/higgs-tts-3-4b/blob/main/LICENSE).

If you selected `--with-import` during setup, skip the tool installation. Otherwise run the one-time [setup script](../scripts/setup-import.sh) from the repository root on the desktop. It supports Linux x86-64 and ARM64 and needs FFmpeg, curl, tar with gzip and bzip2, and sha256sum. It downloads a checksum-verified CPU build of [ONNX Runtime](https://github.com/microsoft/onnxruntime/releases/tag/v1.32.0) and the [Silero VAD](https://github.com/snakers4/silero-vad/tree/v5.1.2) and [SenseVoiceSmall](https://k2-fsa.github.io/sherpa/onnx/sense-voice/pretrained.html) models.

**Upgrading an existing importer?** Run setup again in the same tools directory. It reuses verified models and installs the native runtime. Existing voices need no conversion. If you reimport a recording, confidence scores and individual transcribed words may differ.

```sh
cargo build --release --locked
./scripts/setup-import.sh
```

The Rust importer uses FFmpeg to decode media and loads ONNX Runtime during analysis. Candidate selection and acoustic verification also use these tools. Recording analysis runs offline on the CPU and needs no speech model. You can import before [configuring desktop speech](setup.md) unless you want Kirika to [generate missing expressions](#require-complete-coverage).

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

### Require complete coverage

Ordinary imports preserve the detected expressions. Add `--emotions all` to reject incomplete imports. Add `--fill-missing` to have Higgs synthesize the absent expressions before publishing the voice. This uses your saved worker and backend. It does not train a model. Use `--higgs-model PATH` to select an external GGUF or choose between registered Higgs models.

If the GPU runs out of memory, retry with `--backend cpu` and omit `--device`. You can also choose CPU from the start. Higgs needs several GiB of system RAM and may take minutes to generate the clips.

```sh
kirika voices import assistant --source ./recordings --language ja \
  --emotions all --fill-missing --backend cpu
```

The same [backend options](setup.md#choose-a-model-and-hardware) apply to `voices import --fill-missing`, `voices create`, `voices enrich` and `voices verify --synthesize`. Use `--backend gpu` to require a GPU, or select `cuda` or `vulkan` explicitly. Use `--device` to select a GPU or `--device auto` to clear a saved selector. These overrides apply only to synthesis for this command. Kirika never switches from GPU to CPU automatically.

The retained training dataset still contains only accepted source clips. Generated expressions stay separate. Failed analysis or synthesis leaves the new voice unpublished.

### How Kirika selects a reference

Kirika splits speech at pauses, limits continuous segments to 20 seconds and rejects silent, heavily clipped, non-speech or untranscribable segments and clips shorter than one second. It keeps the highest-scoring candidate for each detected emotion. Ranking favors strong emotion and transcription scores, a high fraction of speech, 8–15 seconds of audio and little clipping. A neutral clip becomes the base when available. Otherwise the highest-scoring clip becomes the base. Uncertain detections can serve as a base only.

Each selected clip is saved as a 24 kHz mono PCM16 `reference.wav` with a UTF-8 `reference.txt`. The base is at the voice root. Expressive references live under `emotions/<label>/`. Standalone, HTTP and MCP speech all use the mapping below. Higgs also applies the requested delivery tag. Qwen Base receives the selected pair and plain text. It uses full reference conditioning, so how much expression carries over depends on the model, recording and text.

| Requested `--emotion` | Preferred reference |
| --- | --- |
| `elation`, `amusement`, `enthusiasm` | `happy` |
| `anger`, `sadness`, `surprise` | `angry`, `sad`, `surprised`, respectively |
| `fear`, `disgust` | `fearful`, `disgusted`, respectively |
| Omitted | Base |
| Other or unavailable | Higgs uses the base with the requested tag. Qwen Base rejects the request. |

**Review the results before restarting the server.** Transcription can miss words, and a subdued emotional reading can be classified as neutral. The private `metadata.json` records the source, start time in seconds, duration and scores for each winner. `emotion_score` excludes the model’s unknown token. `unknown_score` gives its original weight. Kirika treats scores below 0.55 for a named label or above 0.95 for unknown as ambiguous. Use these scores to compare clips. Their values are uncalibrated. Correct transcripts as needed and keep the entire voice directory private.

```sh
voice="${XDG_DATA_HOME:-$HOME/.local/share}/kirika/voices/assistant"
cat "$voice/metadata.json"
cat "$voice/reference.txt"
pw-play "$voice/reference.wav"
kirika speak --voice assistant --emotion elation 'All twelve tests passed!'
```

With Qwen Base the example requires a happy reference. To change the default on an existing reference-based installation, run `kirika voices default assistant`. Restart the server and check `kirika voices list --remote`. Clients see one public name per voice. Only the desktop needs the reference files.

## Design a voice

Use a local [Qwen3-TTS 1.7B VoiceDesign](https://github.com/0xShug0/audio.cpp/blob/v0.9.9/docs/models/qwen3_tts.md#qwen3-tts-voicedesign) GGUF to make one speaker reference. The designer takes a description and reads a prepared script. Kirika then uses that recording to clone the same speaker across expressions. Qwen VoiceDesign is the default designer and requires `--description`. Its default is `--emotions all`, which also needs Higgs. Creation uses local files. On a managed installation, [download the designer](setup.md#model-catalog) once, then create a neutral voice from a prompt without recordings or training.

```sh
kirika models download qwen-voicedesign
kirika voices create narrator --language ja --seed 42 --emotions available \
  --description "A mature, warm Japanese narrator with a soft, airy voice"
kirika voices preview narrator
```

For a local designer and a complete set of expressions, use a fresh name and a Higgs model.

```sh
kirika voices create storyteller --designer qwen-voicedesign \
  --description "A mature, warm Japanese narrator with a soft, airy voice" \
  --language ja --model /models/qwen-design.gguf --seed 42 \
  --higgs-model /models/higgs.gguf
```

- Use `--emotions available` without generation options to create just the base for preview. You can enrich it later. Use a new name and a different seed to compare another identity.
- Use `--candidates 4` to try four successive seeds and choose a clear neutral reading using SenseVoice, language, transcript agreement and clipping checks. The default is one take. Preview it to judge the voice against your description.
- Without `--model`, Kirika looks for the built-in VoiceDesign file in the configured models directory shown by `kirika paths`. Both creation and enrichment accept `--engine /path/to/audiocpp_server`, `--backend` and `--device` to override saved settings. They leave the configured default and active model unchanged.
- Design and generation scripts support `en`, `ja`, `zh` and `ko`. This limits the preparation scripts only. The synthesis model determines playback languages.

## Fill missing expressions

```sh
kirika voices enrich assistant --missing-emotions --generator higgs \
  --higgs-model /models/higgs.gguf --language ja
kirika voices inspect assistant --json
kirika voices preview assistant --emotion happy
```

Use `--emotions happy,sad` instead of `--missing-emotions` for a subset. Existing recordings are preserved. Kirika rejects malformed pairs and symlinks. For older voices without language metadata, generation defaults to English. Pass `--language` to select another language. The generator uses the base pair and an emotion tag for each script. Only the spoken words go into the transcript.

If Higgs reaches its generation limit or returns less than one second of audio, Kirika retries just that expression with the next seed. It tries up to three seeds per expression by default. For example, if `fearful` fails at seed 42, Kirika tries 43 and then 44 if needed. The base voice stays the same and each other expression still starts at 42. If all attempts fail, Kirika leaves the new recordings unpublished.

New pairs include a private versioned `voice.toml` alongside the WAV and transcript. It records language, emotion and origin, including the seed and description for designed voices. Old pairs still work. Keep these files private and include the entire directory in backups. Inspection reports missing labels and whether coverage is partial or complete. Complete means a valid base and six expressive pairs exist. The base can be non-neutral if no neutral recording was available.

### Verify expression and speaker identity

A valid WAV can still sound like the wrong person or convey a different emotion. Install the [analysis tools](#import-recordings) and obtain the original [Qwen 0.6B Base snapshot](#train-and-export-a-qwen-speaker) with its speaker encoder. Run the first check on the stored clips and the second on the same sentence synthesized with each available expression. The second check uses the configured Higgs or Qwen Base model, with temporary audio and no playback.

```sh
kirika models download qwen-base-bf16
kirika voices verify assistant
kirika voices verify assistant --language ja \
  --synthesize '会議は午後三時から始まります。資料は机の上にあります。'
```

To use an existing snapshot elsewhere, pass `--base /path/to/snapshot`. The JSON report includes per-expression results. Incomplete coverage or failed checks return a nonzero exit status. The base is tested for neutral delivery. The other clips must match their labels. Kirika checks SenseVoice predictions, normalized transcript agreement (at least 0.75), clipped samples (at most 1%) and speaker embedding cosine similarity (default minimum 0.65, adjustable with `--min-similarity`). These thresholds are heuristics. Listen to the results before relying on them. Verification describes that run and is never cached as a permanent guarantee.

To screen **generated expressions before installation**, pass `--verify-base /path/to/snapshot` when generating. Kirika tries up to three seeds per missing expression and keeps the first passing clip. Adjust with `--attempts 1` through `--attempts 10`. Use `--tools-dir` for a nonstandard analysis installation. If no candidate passes, Kirika stops before publishing the generated pairs. Existing recordings are unaffected.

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

For an existing [audio.cpp installation](manual-install.md), use `kirika setup local --configure-only --engine /path/to/audiocpp_server --model /path/to/base.gguf --voice assistant --backend cpu --languages en,ja`. Use a Qwen3-TTS **Base** GGUF for reference cloning.

### Packaged speakers

For an instruction-capable Qwen 1.7B CustomVoice GGUF, run `kirika setup local --configure-only --model /models/custom.gguf --speaker Vivian --speaker-instructions --backend cpu`. Kirika translates an emotion into a separate style instruction. Only enable this for a compatible checkpoint. The speaker selected by `--speaker` is the default. Other speakers in the same GGUF are available by name. Kirika preserves the spelling of the configured default and lists the other speaker IDs in lowercase. CustomVoice requires an embedded speaker table. The 0.6B exports below do not support this mode. Keep the original references to switch back to emotional cloning.

## Use several models together

Start with an existing desktop or headless setup. Stop the service before adding or removing models or changing the saved default. Use `kirika shutdown` for an on-demand server. The initial model stays configured, with its current family name as its model ID.

Run `kirika models catalog` to see the [available packages](setup.md#model-catalog). For example, on a Kokoro installation, add Qwen CustomVoice using **one** of these commands.

```sh
kirika models add custom --download qwen-custom-0.6b
kirika models add custom --model /models/custom.gguf
```

The managed downloads are Q8 GGUFs. [0.6B](https://huggingface.co/estebanstifli/audio.cpp-gguf/tree/ebba44113306dc996012876fda7ea0f0bd21b8f0/Qwen3-TTS-12Hz-0.6B-CustomVoice-GGUF) is 1.71 GB and [1.7B](https://huggingface.co/audio-cpp/audio.cpp-gguf/tree/b0cc520b36ebcf0434a97184224a670677379895/Qwen3-TTS-12Hz-1.7B-CustomVoice-GGUF) is 2.82 GB. For the larger version use `--download qwen-custom-1.7b --speaker-instructions`. Both original Qwen checkpoints are Apache-2.0. Other managed choices are `kokoro`, `kokoro-multilingual`, `qwen-base` and `higgs`. A managed worker may need an update to include Qwen support. For a manual installation, supply local files with `--model` and use a worker that supports all selected families.

```sh
kirika models list
kirika models inspect custom
kirika voices inspect vivian --json
kirika voices default vivian
kirika serve
```

In a terminal, `kirika models list` shows the model IDs, families and voice counts. A ✓ marks the model that supplies the default voice. Use `kirika models inspect custom` to see the file path and public voice names. The [JSON output](../README.md#terminal-and-script-output) of `models list` includes those details for every model.

In another terminal, switch voices for each request. The last request uses the saved default again.

```sh
kirika voices list
kirika notify --voice serena 'The review is ready.'
kirika notify --voice af_heart 'The build finished.'
kirika notify 'Tests passed.'
```

CLI, MCP, HTTP and notification profiles share the public names. Standalone `speak` uses the same catalog with the service stopped. The model and voice stay fixed across all chunks of one message. Each voice accepts its own delivery controls.

### References, trained exports and aliases

A Base or Higgs model discovers installed references. Use `--voice` to select an existing reference and `--prefix` to keep names unique. For example, to make `assistant` available as `base-assistant` and a separately trained version as `reader`, run

```sh
kirika models add base --download qwen-base --voice assistant --prefix base-
kirika models add trained --model /models/assistant.gguf --speaker assistant --trained --alias assistant=reader
```

Use `--alias SPEAKER=NAME` once per exception. It takes precedence over the prefix. Conflicting public names prevent registration. A later reference import can also create a conflict at startup. Give additional models a prefix when they share a reference library. Run `kirika models remove ID` to unregister an additional model without deleting its files. Select another default first if necessary. Use setup to replace the initial model.

### Memory and startup

All models share the initial model's worker and backend. Kirika warms the default model and keeps one model resident by default. Switching between speakers in one CustomVoice file reuses the loaded weights. Switching to a different GGUF can add cold-start latency, including between separately trained voices. To keep more models resident, set the top-level `max_loaded_models` in `config.toml` to a positive integer such as `2` and restart. Budget RAM or VRAM for the largest combination. Idle unload still releases the entire worker.

## Train and export a Qwen speaker

Choose a method for the same imported dataset. Use the same method for training and export. The two methods have separate output directories and can coexist.

| Method | What changes | Training hardware |
| --- | --- | --- |
| `--method embedding` (default) | Fits one speaker vector from retained recordings. The multilingual model stays frozen and transcripts do not drive learning. | CPU, built into Kirika |
| `--method full` | Uses paired transcripts and speech to update the text projection, embeddings, talker, acoustic code predictor and output heads. | CPU or CUDA with the optional Rust trainer |

1. Import a single speaker with `--keep-dataset` and review the clips. Each row of `dataset/train.jsonl` names a numbered WAV in that directory, its transcript and the shared `../reference.wav`. Remove rows for unwanted clips and correct transcription errors. Full training uses those words as inputs. The original reference pair remains available to both Higgs and Qwen Base.
2. Obtain the original [0.6B Base snapshot](https://huggingface.co/Qwen/Qwen3-TTS-12Hz-0.6B-Base/tree/5d83992436eae1d760afd27aff78a71d676296fc) once. Training reads BF16 safetensors, tokenizer files and configuration. The inference GGUF alone is insufficient. Allow about 2.5 GB for the snapshot, then about 2.5 GB for each checkpoint and 1.7 GB for each Q8 export, plus recordings and temporary space.
3. Use the managed CPU installation above for the converter, or provide a trusted [audio.cpp converter](https://github.com/0xShug0/audio.cpp/releases/tag/v0.9.9) with `--converter /path/to/audiocpp_gguf`. Keep the matching model specs and shared libraries beside it. Kirika also checks for `audiocpp_gguf` on `PATH`.

On a managed installation, use the [catalog](setup.md#model-catalog) to fetch and verify the files. The command prints the snapshot directory.

```sh
base="$(kirika models download qwen-base-bf16)"
```

Alternatively, with Git LFS installed, download the tested revision into a new directory.

```sh
base="$PWD/Qwen3-TTS-12Hz-0.6B-Base"
GIT_LFS_SKIP_SMUDGE=1 git clone https://huggingface.co/Qwen/Qwen3-TTS-12Hz-0.6B-Base "$base"
GIT_LFS_SKIP_SMUDGE=1 git -C "$base" checkout 5d83992436eae1d760afd27aff78a71d676296fc
git -C "$base" lfs pull
```

If you have the snapshot already, set `base` to its directory. Without `--base`, training and verification look for the built-in snapshot in the configured models directory shown by `kirika paths`. Stop the server before either workflow. Training and export run offline and leave the active configuration unchanged.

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

Both methods support `q8_0` (default), `q4_k` and `f16`. Each command refuses to overwrite an existing result. To reuse the same voice name, [delete the previous training results](#delete-a-voice-or-retrain-it). If you train on another machine, copy only the exported GGUF to the speech host.

Export prints the absolute model path and speaker name. To activate the exported model after CPU setup, use those values with `setup local --configure-only`. This example uses the full checkpoint and default XDG layout. For embedding fitting use the `qwen3-tts-0.6b` directory.

```sh
voice="${XDG_DATA_HOME:-$HOME/.local/share}/kirika/voices/assistant"
kirika setup local --configure-only --model "$voice/trained/qwen3-tts-0.6b-full/model-q8_0.gguf" \
  --speaker assistant --backend cpu --languages en,ja
kirika speak --language ja --output sample.wav 'おはようございます。'
```

This CustomVoice model exposes one speaker. The GGUF contains the speaker identity and can be used without the dataset or original recordings. Treat it as private. To keep your original setup, [register this export as an additional model](#references-trained-exports-and-aliases). You can also register during export with `kirika voices export assistant --method full --register --alias assistant-full`. The alias sets both the new model ID and the public voice name. Without an alias, both use the training name, which must be free. If registration fails after conversion, the export is kept and can be registered with `models add`.

## Delete a voice or retrain it

Stop the server first. For an on-demand server, run `kirika shutdown`. Each deletion asks for confirmation. Use `--dry-run` to list the paths first or `--yes` to skip the prompt in a script.

**To redo training**, keep the references, emotions and dataset, including your transcript edits. This example deletes the full checkpoint and its GGUF exports, then trains again from the Base snapshot. The fitted embedding stays available.

```sh
kirika voices delete assistant --trained-only --method full
kirika voices train assistant --method full --base "$base" --trainer "$PWD/trainer/target/release/kirika-qwen-train"
```

Use `--method embedding` to remove only the fitted embedding and its exports. Omit `--method` with `--trained-only` to clear both methods.

**To start over with new recordings or a new description**, delete the entire local voice. This permanently removes its base and emotional references, metadata, retained dataset, checkpoints and exports. You can then import or create the same name again.

```sh
kirika voices delete assistant --dry-run
kirika voices delete assistant
```

Check the saved default with `kirika voices list --local`. If you want to delete that reference, select another voice first with `kirika voices default NAME`. Switching to a built-in voice lets you delete the last reference. Qwen Base and Higgs stay registered with zero voices until you add a new reference.

If another model names the reference with `--voice` or `--alias`, remove that registration first. If Kirika uses a model inside the directory being removed, switch models first. Kirika refuses to delete unexpected files or links. Move those aside and retry. Deletion stays inside the selected voice directory. Original source media elsewhere, external model copies and the shared diagnostic cache remain on disk.

## Recover a voice

Back up the entire voice directory, including any emotion subdirectories, datasets, trained models and `metadata.json`. An incomplete default reference prevents startup. Kirika skips invalid additional voices and ignores symlinked directories during discovery. Use regular files for each pair. To repair a voice, stop Kirika, restore the matching pair and restart `serve`. For a new synthetic voice, choose a free name and use `kirika voices create NAME --designer higgs`.

Existing configurations retain their default `voice_dir`. Its directory name identifies the voice, with `default` as a fallback for legacy names outside the naming rules. The configured default takes precedence over a library entry of the same name. Each default reference pair gets its own error cache. Startup checks the cache and regenerates missing or invalid clips.

The CLI passes the voice presets to the worker through a private settings file and receives PCM16 over a Unix socket. Ctrl+C cancels standalone speech. On Linux, if Kirika dies abruptly, the kernel terminates its child processes. The next worker launch with the same profile and runtime directory clears any leftover `worker.sock` and `worker.json` before starting. An idle worker failure triggers automatic recovery within a running server. If the CLI itself exits, start it again with `kirika serve`.
