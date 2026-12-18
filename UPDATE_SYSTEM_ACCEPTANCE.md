# Update System Acceptance Report

Date: 2026-12-19  
Branch: `m1-v263-validation`  
Application release target: `2.6.3-rs.1`  
Upstream compatibility: `2.6.3`

## Summary

The GitHub-based signed self-update system is implemented locally across signing verification, versioning, transactional 3-binary installation/rollback/recovery, CLI `upgrade`/`update`, TUI `/update`, private GitHub authentication, and approval-gated release automation. Production publishing remains intentionally disabled (`if: ${{ false }}` on `sign-and-draft` in `.github/workflows/release-production.yml`). No push, remote creation, signing-key generation, or release publication occurred.

## Acceptance Checklist

| Requirement | Status | Evidence |
| --- | --- | --- |
| Trusted build-time Ed25519 key (`trusted_release_key()`) | Verified | `crates/opencode-rs/src/release.rs`; rejects missing, empty, wrong-length, malformed, whitespace-padded, invalid curve keys; runtime env cannot override |
| Exact `SHA256SUMS` Ed25519 signature + `key_id` check | Verified | `release::security_tests::signature_verification_cases` & `signed_download_manifest_cancel_and_private_auth` |
| `AppVersion` parsing, ordering, channels, tag formatting | Verified | `2.6.3-rs.1 < 2.6.3-rs.2 < 2.6.3-rs.3-beta.1 < 2.6.3-rs.3 < 2.6.4-rs.1` |
| Archive security (`tar.gz` and `zip`) | Verified | Rejects traversal, symlinks, hardlinks, duplicates, unexpected files (`oc_plugin::zip::list_entries` added for full ZIP central-directory scan) |
| Transactional 3-binary install, failure injection, rollback & journal recovery | Verified | `FailPoint::{AfterStage, AfterBackup, MidSwap(0..=2), AfterSwap}` + interrupted `swapping` journal recovery |
| CLI `upgrade` / `update` flags (`--check`, `--yes`, `--channel`, `--version`) | Verified | `crates/opencode-rs/src/cli/spec/root.rs`, `cli/mod.rs`, `commands/upgrade.rs`; package-manager refusal & downgrade guard |
| TUI `/update` release notes, progress, cancellation, restart | Verified | `crates/oc-tui/src/app/update.rs`, `commands/launch.rs`; `oc-tui` `update_tests`: 5/5 passed |
| Private GitHub authentication (401/403/404, no token leaks) | Verified | `asset.api_url` + `Accept: application/octet-stream` + bearer token tested via local mock server |
| Release workflows YAML & shell validation | Verified | Ruby YAML validation passed for `ci.yml`, `package-release.yml`, `release-production.yml`; `bash -n scripts/verify-release-candidate.sh` passed |
| Formatting check | Verified | `cargo fmt --all -- --check` passed on Fedora |
| Strict Clippy (`-D warnings`) | Verified | `cargo clippy --locked -p opencode-rs --all-targets -- -D warnings` passed on Fedora in 9.83s |
| Fedora focused updater security tests | Verified | `release::security_tests`: **6 passed; 0 failed** (0.10s) |
| Fedora `oc-tui` update tests | Verified | `app::update_tests`: **5 passed; 0 failed** (3.67s) |
| macOS M1 build & tests | Verified | `release::security_tests`: **6 passed; 0 failed** (1.39s) on `/Volumes/WD-SN770` cache |

## Exact Verification Commands & Results

### Fedora (`fedora-ts`, `~/oc-updater-check`, `TMPDIR=$HOME/oc-updater-check/.tmp`, `CARGO_BUILD_JOBS=1`, `CARGO_INCREMENTAL=0`)
- `cargo fmt --all -- --check` → exit 0
- `cargo check --locked -p opencode-rs --tests` → exit 0 (6.35s)
- `cargo test --locked -p opencode-rs --bin opencode-rs release::security_tests` → **6 passed; 0 failed** (0.10s)
- `cargo test --locked -p oc-tui update_tests` → **5 passed; 0 failed** (3.67s)
- `cargo clippy --locked -p opencode-rs --all-targets -- -D warnings` → exit 0 (9.83s)

Note: Initial Fedora run hit `/tmp` tmpfs disk quota (`81%` full) during `ring` compilation. Redirecting `TMPDIR` to `~/oc-updater-check/.tmp` on NVMe (`43G` free) resolved it completely (environmental, not a source issue).

### Workflow & Script Syntax (macOS)
- `ruby -ryaml -e 'YAML.load_file(...)'` on `ci.yml`, `package-release.yml`, `release-production.yml` → all valid YAML
- `bash -n scripts/verify-release-candidate.sh` → exit 0

### macOS Apple Silicon M1 (`/Volumes/WD-SN770/codex-cache/opencode-rust-prepush-263/build-target`)
- Existing background run PID 17614 (`cargo test --locked -p opencode-rs --bin opencode-rs release::tests` without `--features upstream-fixtures`) completed: exit 0, `0 passed; 0 failed; 120 filtered out` (28m53s).
- New `cargo test --locked -p opencode-rs --bin opencode-rs release::security_tests` passed: **6 passed; 0 failed; 114 filtered out** (1.39s, build 18m15s, exit 0).

## Remaining Blockers Before Live Production Release

1. No production Ed25519 signing keypair has been generated or pinned in `OPENCODE_RS_RELEASE_PUBKEY` / `RELEASE_SIGNING_KEY_B64`.
2. No private GitHub remote, push, or hosted GitHub Actions run has been performed yet.
3. `sign-and-draft` in `.github/workflows/release-production.yml` stays disabled (`if: ${{ false }}`) until explicit user authorization.
4. Release packaging targets `linux-x64` and `darwin-arm64` only (Windows/Linux ARM64 are not yet release-verified).

## Production-Readiness Verdict

**Code-ready for local commit and an explicitly authorized first private GitHub push.** Not yet live-release-active until a production Ed25519 key is provisioned in the protected GitHub `production-release` environment, hosted CI + packaging runs pass, and draft release publication is explicitly authorized.
