# Repository Guidelines

## Project Structure

Kirika is a Rust 2024 application for local speech notifications and benchmarking. Start in `src/main.rs` for CLI dispatch and feature gates. The client and stdio MCP adapter are available in both builds. Keep server-only modules such as `service`, `queue`, and `engine` behind `#[cfg(feature = "server")]`.

Setup code lives in `src/setup/`. The systemd unit is in `systemd/`, and `scripts/setup-import.sh` prepares the optional offline importer. Integration tests live in `tests/`. The worker stand-in is in `tests/fixtures/mock_worker.rs`.

## Build and Run

Run commands from the repository root. The Linux release workflow uses Rust 1.100.0.

- `cargo build --release --locked` builds the default server and client binary.
- Add `--no-default-features` to build the client alone.
- `./target/release/kirika serve --simulate` starts the default build’s HTTP service without downloading model weights or playing audio. Run `./target/release/kirika status` in another terminal to check readiness.

## Coding Style

Use four-space indentation, `snake_case` for modules and functions, and `UpperCamelCase` for types. Check formatting with `cargo fmt --check`. Run `cargo clippy --locked --all-targets --all-features -- -D warnings`, then repeat with `--no-default-features` replacing `--all-features`.

This project must be Python free - Python scripts can be generated for the preliminary testing of some concept, but in the end no Python script must reside in the repository.

This project should not be compatible with previous versions unless specified to be compatible. Do not write adaptors for legacy code or configuration.

## Testing

Run both `cargo test --locked` and `cargo test --locked --no-default-features`. Put unit tests beside the implementation. Use `#[test]` for synchronous cases and `#[tokio::test]` for async cases. Name tests after observable behavior, such as `headless_setup_preserves_the_external_worker_and_model`.

For HTTP changes, run `cargo test --locked --test http loopback_cli -- --ignored --nocapture`. Check “Development checks” in `README.md` for prerequisites before running other ignored tests.

## Commits and Pull Requests

The short Git history uses brief, capitalized subjects such as “Build and installation.” Keep each commit focused. In pull requests, describe the behavior change, link related issues, and list the build variants and tests you ran. Flag any hardware-dependent checks you skipped.
