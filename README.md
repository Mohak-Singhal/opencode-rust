# OpenCode-compatible Rust CLI

This workspace is an **independent Rust port** implementing an OpenCode 2.6.3-compatible CLI and HTTP API. It is not affiliated with, endorsed by, or produced by the upstream OpenCode project (`anomalyco/opencode`). The executable is `opencode-rs`; the API contract is maintained in `assets/openapi.json`.

## Licensing and attribution

- Rust code in this repository is licensed under the MIT License in [`LICENSE`](LICENSE) (Copyright (c) 2026 sphinxid).
- Portions derived from upstream OpenCode v2.6.3 (including bundled prompt/skill assets under `assets/` and the `@opencode/codemode` Bun worker dependency) remain under upstream's MIT License in [`LICENSE-opencode`](LICENSE-opencode) (Copyright (c) 2025 opencode).
- Both license texts are retained in this repository as required. No official OpenCode affiliation is claimed.

## Requirements

- Rust 1.100.0 (pinned in `rust-toolchain.toml`, with `rustfmt` and `clippy`).
- Bun 1.4.4 for the bundled JavaScript workers.
- Node.js for parity and differential scripts.
- Python 3 for API code generation checks.

## Build and run

`./run.sh --version` builds the Bun workers and launches the release CLI. By default, Cargo artifacts go to the worktree's local `target/` directory so a removable-volume disconnect cannot interrupt compiler memory-mapped files. Cargo builds are serialized by default to limit memory pressure; override `CARGO_BUILD_JOBS` only when the host has sufficient headroom. Set `OPENCODE_RUST_CACHE_DIR` to explicitly choose another cache location.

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
- [Update System](UPDATE_SYSTEM.md) documents the signed GitHub self-update system, CLI `upgrade`/`update`, TUI `/update`, private repo authentication, and approval-gated release automation.
- [Update System Acceptance](UPDATE_SYSTEM_ACCEPTANCE.md) records the verification results and remaining release-activation prerequisites.

Windows x64 now runs native build, CLI, Bun worker, npm installer and ZIP checks in pull request CI. The protected production release must pass Windows native packaging and npm/Bun installation smoke tests before Windows is marked as release-verified.

### Google AI Plan OAuth configuration

Google AI Plan authentication no longer embeds third-party OAuth application credentials.
Configure an OAuth client that you are authorized to use before signing in:

```sh
export OPENCODE_GOOGLE_OAUTH_CLIENT_ID='your-google-oauth-client-id'
# Only when your registered client requires a secret:
export OPENCODE_GOOGLE_OAUTH_CLIENT_SECRET='your-google-oauth-client-secret'
```

The OAuth client must permit the loopback redirect URI used by this integration.
For desktop/public clients, prefer an appropriate PKCE-enabled client without a
confidential secret. Do not commit credentials, and revoke any credential that
was exposed or is no longer authorized for use.
