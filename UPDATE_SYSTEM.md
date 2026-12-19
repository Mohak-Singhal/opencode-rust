# GitHub-based Signed Self-Update System

## Overview

`opencode-rs` implements a signed GitHub self-update system under `crates/opencode-rs/src/release/` with CLI integration (`opencode-rs upgrade` / `opencode-rs update`) and TUI integration (`/update` under `crates/oc-tui/src/app/update.rs`).

## Trust Model & Signing Key Integration

- Builds read the trusted Ed25519 verifying key from **build-time configuration only**: `option_env!("OPENCODE_RS_RELEASE_PUBKEY")` (64 hexadecimal characters representing a valid 32-byte Ed25519 public key).
- `parse_release_key()` rejects missing, empty, malformed, wrong-length, whitespace-padded, and invalid curve-point keys.
- Runtime environment variables **cannot** override or replace the pinned production key.
- `download_verified()` **requires** a non-optional `trusted_key: &[u8; 32]`; there is no unsigned production fallback.
- `SHA256SUMS.sig` carries base64-encoded `key_id(8 bytes) || Ed25519 signature(64 bytes)` where `key_id = SHA-256(pubkey)[0..8]`. The signature is verified over the exact `SHA256SUMS` bytes before any checksum or manifest is trusted.
- When `release-manifest.json` is present, its `tag`, per-artifact `sha256`, and `size` are cross-checked against `SHA256SUMS` and the actual downloaded byte count.
- GitHub's per-asset `digest` (`sha256:<hex>`) is checked as defense in depth when present.
- Synthetic test keys can be injected explicitly via `download_verified()` / `install_with_key()` / `install_with_options()`.

## Versioning

- Application release version (`AppVersion`, e.g. `2.6.3-rs.1`) is distinct from upstream OpenCode compatibility version (`2.6.3`).
- Ordering: compatibility `(major, minor, patch)`, then `rs` counter (`0 < 1 < 2 < 3`), then prerelease identifiers (empty/stable sorts after prereleases):
  `2.6.3-rs.1 < 2.6.3-rs.2 < 2.6.3-rs.3-beta.1 < 2.6.3-rs.3 < 2.6.4-rs.1`.
- Stable tags follow `v2.6.3-rs.1`; prerelease tags follow `v2.6.3-rs.3-beta.1`.
- `check.rs` compares full `AppVersion` values (not just compatibility `Version`).

## Transactional Installation & Rollback

All three executables update together as one transaction in `crates/opencode-rs/src/release/replace.rs`:

- `opencode-rs` (or `opencode-rs.exe`)
- `opencode-rs-codemode-bun-worker` (or `.exe`)
- `opencode-rs-bun-fetch-worker` (or `.exe`)

Transaction flow:
1. Acquire exclusive `cli-upgrade` file lock (`oc_util::flock`).
2. Check target directory writability before downloading.
3. Run `recover_interrupted()` to roll back any interrupted `.opencode-rs-upgrade-txn.json` journal from a previous crash (`backedup` / `swapping` phases restore backup files; `staging` / `committed` clean up leftover artifacts).
4. Download, signature-verify, manifest-verify, checksum-verify (capped at 2 GiB, cancellable).
5. Extract and validate archive structure (`tar.gz` and `zip`): reject path traversal, absolute paths, backslashes, null bytes, symlinks, hardlinks, special tar entries, duplicate entries, unexpected files, and missing required executables.
6. Stage all three executables in a unique `.opencode-rs-stage-<txn>` directory on the same filesystem with executable permissions preserved.
7. Sanity-check staged `opencode-rs --version` in empty isolated directories and verify both workers are non-empty regular files.
8. Back up existing executables into `.opencode-rs-backup-<txn>` and write journal (`backedup` → `swapping`).
9. Swap all three executables. On any failure, restore every backed-up executable automatically and report rollback status; if rollback itself fails, preserve the backup directory and journal for recovery.
10. Mark journal `committed`, remove staging/backup/journal, and sync directory.

User configuration, data, sessions, and state are never modified.

## CLI Upgrade

```sh
opencode-rs upgrade
opencode-rs update
opencode-rs upgrade --check
opencode-rs upgrade --yes
opencode-rs upgrade --channel stable
opencode-rs upgrade --channel prerelease
opencode-rs upgrade --version 2.6.3-rs.1
```

- `--check` prints current/target version, channel, signature/key status, and release notes preview without modifying anything.
- Package-manager-managed installs (`brew`, `npm`, `pnpm`, `bun`, `yarn`, `vp`, `winget`) are detected and refused with upgrade guidance.
- Downgrades are refused unless explicitly confirmed interactively or via `--yes`.
- `opencode-rs upgrade --version <ver>` is rewritten internally to `--target-version` so it does not trigger the global `--version` action flag.

## TUI `/update`

- Shares `crate::release` (`check`, `apply_with_progress`).
- Displays available version and release notes preview when provided.
- Requests user confirmation (`Skip` / `Update`).
- Downloads asynchronously with live progress percentage / MiB readout.
- Supports cancellation via `Cancel` button during download.
- Reports failure/rollback errors clearly and offers `Restart` on success.

## Private GitHub Authentication

- Reads `GITHUB_TOKEN` / `GH_TOKEN` only for the real GitHub API (`OPENCODE_RS_TEST_RELEASES_API` overrides never receive real env tokens).
- Authenticated asset downloads use `asset.api_url` with `Accept: application/octet-stream` and `Authorization: Bearer <token>`.
- Public unauthenticated releases remain supported without any token.
- Tokens are never embedded or logged.
- HTTP `401` (invalid/expired token), `403` (insufficient permissions vs rate limit), and `404` (private repo / missing release) return clear, token-free error messages.

## Release Automation

- `.github/workflows/ci.yml`: formatting, clippy, audit, codegen freshness, parity, tests, and gitleaks history scan.
- `.github/workflows/package-release.yml`: manual, non-publishing release-candidate packaging for `linux-x64` and `darwin-arm64`.
- `.github/workflows/release-production.yml`: manual `workflow_dispatch` workflow with tag validation, `APP_VERSION` consistency check, `linux-x64` and `darwin-arm64` packaging + `verify-release-candidate.sh`, and a complete Ed25519 signing/verification + `release-manifest.json` + draft-release job (`sign-and-draft`) using the protected `production-release` environment. **Intentionally disabled via `if: ${{ false }}`** until all acceptance gates pass and publication is explicitly authorized.
- `scripts/verify-release-candidate.sh`: rejects unsafe tar paths, symlinks, hardlinks, wrong platforms, missing workers/licenses, and smoke-tests CLI execution.

## Current Limitations

- Production signing key (`OPENCODE_RS_RELEASE_PUBKEY` / `RELEASE_SIGNING_KEY_B64`) has not been generated or configured yet.
- Release-candidate and production workflows target `linux-x64` and `darwin-arm64` only.
- No remote push, GitHub Release, or live hosted GitHub Actions run has occurred yet.

## GitHub production-release environment (configured 2026-12-19)

The `production-release` GitHub environment has been created with a required review by the repository owner. The publishing job remains disabled in source, and no release or tag has been created. The workflow now rejects release builds without a valid 64-hex-character `OPENCODE_RS_RELEASE_PUBKEY` repository variable.

**Signing-key provisioning remains pending.** Generate the production Ed25519 keypair only with an explicit secure recovery/backup plan. Configure the public key as the repository variable `OPENCODE_RS_RELEASE_PUBKEY`, and the private seed as the `RELEASE_SIGNING_KEY_B64` secret in the protected `production-release` environment. Never commit either the seed or an unencrypted backup. Because the release binary embeds the public key, configure the key before compiling production artifacts. A signed release cannot be installed by a binary built without the matching trusted public key.

After a signed test-release installation succeeds on Linux and macOS, enable the `sign-and-draft` job in a reviewed change, push that change with authorization, and manually approve a draft release. Publishing a draft to users remains a separate explicit decision.

### Release tag integrity

The manual production workflow checks out the explicitly requested Git tag in **every** job and verifies that the checked-out commit is tagged correctly. This prevents `workflow_dispatch` on `main` from accidentally packaging a different commit than the version requested. Create and push an approved annotated release tag only after its commit passes required checks; do not reuse an existing release tag for a different commit.
