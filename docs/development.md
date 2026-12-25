# Development and benchmarks

Run commands from the repository root. The release workflow uses Rust 1.100.0.

## Development checks

```sh
cargo fmt --check
cargo clippy --locked --all-targets --no-default-features -- -D warnings
cargo test --locked --no-default-features
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked
```

The default Rust tests cover speech segmentation, ranking, transcription decoding and file discovery without downloading models.

### Changing the CLI

Define commands in [src/cli](../src/cli/mod.rs). Give each command only the argument groups it uses and destructure them in its handler. Keep historical spellings in [compat.rs](../src/cli/compat.rs). Add a test for each new option's effect and for rejection in unrelated modes.

The pull request workflow runs the tests for both builds. The tests check clap's definitions and compare the complete command tree with the [server](../src/cli/server.txt) and [client](../src/cli/client.txt) inventories. Each line lists a command and its arguments. A pipe separates aliases, `!` marks required arguments and `(hidden)` marks internal entries.

After an intentional change, regenerate the inventories, review the diff and rerun the tests without the update variable.

```sh
KIRIKA_UPDATE_CLI=1 cargo test --locked --bin kirika cli::tests::command_inventory
KIRIKA_UPDATE_CLI=1 cargo test --locked --no-default-features --bin kirika cli::tests::command_inventory
git diff -- src/cli/server.txt src/cli/client.txt
```

## Release a new version

Install [cargo-release](https://github.com/crate-ci/cargo-release) once. Kirika uses Git’s SHA-256 object format, which requires [experimental support in git2](https://github.com/rust-lang/git2-rs/blob/main/Cargo.toml). Enable its HTTPS feature as well for thread-safe hashing.

```sh
cargo install cargo-release --version 1.1.7 --locked --features git2/unstable-sha256,git2/https
```

Start on a clean branch. Preview the bump, then execute it. Use `minor` or `major` in place of `patch` for a larger release.

```sh
git fetch --tags origin
cargo release patch
cargo release patch --execute
git show HEAD
```

For example, from `0.1.1`, a patch release updates `Cargo.toml` and `Cargo.lock` to `0.1.2`, commits both files and tags that commit `v0.1.2`. [The release configuration](../release.toml) keeps the commit and tag local.

`cargo-release` 1.1.7 checks the crates.io index and may print `Publishing kirika`. Kirika disables uploads with `publish = false` in `Cargo.toml`. Run `cargo release config` to verify both `publish = false` and `push = false`.

After review, push the branch and the release tag on the current commit together.

```sh
git push --atomic origin HEAD "refs/tags/$(git describe --tags --exact-match --match 'v*')"
```

Pushing the tag starts the Linux release workflow, which checks the package version before testing and the binary version before publishing.

## Optional integration tests

### Simulator and mock worker

The loopback and MCP tests use temporary configurations. Allow loopback TCP, including `127.0.0.2` for tests that simulate a second machine.

The mock-worker tests launch a [Rust fixture](../tests/fixtures/mock_worker.rs) over a Unix domain socket. They exercise long WAV export, worker recovery, idle unload, warmup and audio recovery without a GPU or PipeWire session. The service tests also use loopback TCP.

```sh
cargo test --locked --test http loopback_cli -- --ignored --nocapture
cargo test --locked --test http two_adapters -- --ignored --nocapture
cargo test --locked --test http remote_cli_and_adapter -- --ignored --nocapture
cargo test --locked --test http remote_playback -- --ignored --nocapture
cargo test --locked --test mock_worker -- --include-ignored
```

The wildcard test briefly opens an authenticated simulator on all IPv4 interfaces.

```sh
cargo test --locked --test http wildcard_bind -- --ignored --nocapture
```

### Client-only build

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

### Offline importer

The optional [end-to-end import test](../tests/import.rs) uses a temporary library and an FFmpeg build with the flite filter. With the [import tools](voices.md#import-recordings) installed, run

```sh
tools="${XDG_DATA_HOME:-$HOME/.local/share}/kirika/import"
KIRIKA_TEST_IMPORT_DIR="$tools" cargo test --locked --test import -- --include-ignored
```

### Qwen speaker training

The [Qwen integration tests](../tests/qwen.rs) use synthetic recordings and an isolated library. Build the [optional Rust trainer](voices.md#full-supervised-fine-tuning) first. Set `LIBTORCH` to the LibTorch 2.9.0 directory. Allow about 5 GB of temporary storage and 24 GiB of available RAM for the full CPU test. Use the filter `trains_and_exports` for just the lighter embedding test.

```sh
cargo fmt --manifest-path trainer/Cargo.toml --check
cargo clippy --release --locked --manifest-path trainer/Cargo.toml --all-targets -- -D warnings
cargo test --release --locked --manifest-path trainer/Cargo.toml

KIRIKA_TEST_QWEN_BASE="$PWD/Qwen3-TTS-12Hz-0.6B-Base" \
KIRIKA_TEST_QWEN_TRAINER="$PWD/trainer/target/release/kirika-qwen-train" \
KIRIKA_TEST_QWEN_CONVERTER="${XDG_DATA_HOME:-$HOME/.local/share}/kirika/engines/vulkan/audiocpp_gguf" \
  cargo test --locked --test qwen -- --include-ignored --test-threads=1
```

### Live speech and audio

The live HTTP test requires the initialized Higgs `test` voice, GPU and a desktop PipeWire session. Stop any running server first. The test checks real English, Japanese and cached error playback on isolated ports.

The [lifecycle test](../tests/http/lifecycle.rs) creates two synthetic voices in a temporary profile, damages only its own cache and interrupts its own processes. It requires Linux procfs, installed Higgs workers, a GPU, PipeWire and loopback TCP. The `isolated_probe` test uses an isolated tone.

```sh
cargo test --locked --test http live_http -- --ignored --nocapture
cargo test --locked --test http voice_cache_and_cli_recovery -- --ignored --nocapture
cargo test --locked isolated_probe -- --ignored --nocapture
```

### Agent integration

The opt-in [client integration test](../tests/http/agents.rs) checks that HTTP, Codex CLI and Claude Code share one worker. Stop the resident service first. Run this on a desktop with an initialized voice, GPU and PipeWire session. If either client is outside your `PATH`, supply its absolute path.

```sh
KIRIKA_TEST_CODEX="$(command -v codex)" \
KIRIKA_TEST_CLAUDE="$(command -v claude)" \
  cargo test --locked --features agent-tests --test http http_codex_and_claude -- --ignored --nocapture
```

## Try the simulator

For real CPU speech, use [Kokoro setup](setup.md#choose-a-model-and-hardware). For a silent test, build the CLI and start the simulator. It exercises authentication, queueing and job status without downloading weights or playing sound.

```sh
cargo build --release --locked
./target/release/kirika serve simulate
```

In a second terminal in the project root, check readiness and send a notification.

```sh
./target/release/kirika status
./target/release/kirika voices list --remote
./target/release/kirika notify --voice kirika --emotion elation --event-id demo-1 'All twelve tests passed.'
```

The simulator offers two sample names, `test` (the default) and `kirika`, without reading any recordings. The server returns a receipt immediately. Your job ID will differ.

```json
{"estimated_wait_ms":0,"id":"3e3a2b2d31f1ccd8-1","mode":"simulated","position":1,"replayed":false,"state":"queued"}
```

Check the job with `./target/release/kirika status 3e3a2b2d31f1ccd8-1`, replacing the example ID with the `id` from your receipt. After about half a second, the simulated job reaches `played`. Repeat the same `speak` command to see `"replayed":true` and the original job ID. Press Ctrl+C in the server terminal before switching to live speech.

## Test queue behavior

The silent simulator uses 150 ms of synthesis and 350 ms of playback per job by default. Streaming sends zero-valued samples through the client player. To see HTTP `429`, start the slower simulator below and submit three distinct notifications in quick succession. One plays, one waits and the third is rejected.

```sh
./target/release/kirika serve simulate --queue-capacity 1 --synthesis-ms 500 --playback-ms 3000
```

For failure testing, use `serve simulate --simulate-failure synthesis` to simulate a successful fallback after an inference error, or `serve simulate --simulate-failure playback` to simulate output failure. Each setting affects every job until shutdown.

To exercise real inference privately, use a new recording directory under an existing parent.

```sh
mkdir -p runs
./target/release/kirika serve --isolated-dir runs/listening-test
```

Kirika routes audio through isolated PipeWire ports and saves WAVs by job ID and part number. Use this mode only for messages you want to record. Normal serving saves no notification audio.

Job status includes `queue_wait_ms`, `first_pcm_ms`, `synthesis_ms` and `playback_ms`. Synthesis and playback overlap, so their sum overstates elapsed time. Isolated playback also measures `pipewire_ms` from dispatch to the first signal and counts `pipewire_xruns`. Unmeasured values are `null`.

## Benchmark protocol

Stop the server before benchmarking. Run the benchmark with your saved voice and model.

```sh
./target/release/kirika bench --backend auto --pipewire --trials 30
```

`bench` launches a fresh worker for each prompt. It runs the prompt once cold and then repeats it on the same worker. Higgs and Qwen use three prompts with the same voice. Kokoro uses one prompt matching the configured voice language. Without `--pipewire`, the benchmark only measures synthesis. With it, each trial also plays through a private link between two PipeWire streams. Both streams start disconnected from default hardware. The test uses neither the microphone nor speakers.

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
