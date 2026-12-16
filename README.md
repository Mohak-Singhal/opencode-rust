# OpenCode-compatible Rust CLI

This workspace implements the OpenCode 2.5.1-compatible CLI and HTTP API in Rust. The executable is `opencode-rs`; the API contract is maintained in `assets/openapi.json`.

## Requirements

- Rust 1.100.0 (pinned in `rust-toolchain.toml`, with `rustfmt` and `clippy`).
- Bun 1.4.4 for the bundled JavaScript workers.
- Node.js for parity and differential scripts.
- Python 3 for API code generation checks.

## Build and run

`./run.sh --version` builds the Bun workers and launches the release CLI. By default, Cargo artifacts go to `target/`; set `OPENCODE_RUST_CACHE_DIR` to choose another cache location. The script uses the external WD-SN770 cache only when that volume is actually mounted.

For a direct development build, use `cargo run --locked -p opencode-rs -- --help`.

## Verification

The primary CI checks are:

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo audit
python3 crates/oc-server/codegen/gen.py --check
node scripts/parity-inventory.mjs
cargo test --locked --workspace
```

The Bun worker's locked dependencies are installed in `crates/oc-codemode/bun-worker` with `bun install --frozen-lockfile`.

## API generation

`assets/openapi.json` is the source contract for generated server API types and dispatch. Regenerate with:

```sh
python3 crates/oc-server/codegen/gen.py
```

Check that the committed generated file is current without modifying it:

```sh
python3 crates/oc-server/codegen/gen.py --check
```

CI runs the check mode on every push and pull request.

## Architecture and security

- [Architecture](ARCHITECTURE.md) describes crate responsibilities and request flow.
- [Security](SECURITY.md) documents trust boundaries and operational constraints.

Windows CI is currently a manual readiness workflow; Windows runtime support is not yet release-verified.
