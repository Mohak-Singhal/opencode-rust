# GitHub-based updates and release candidates

## Current state

The CLI already exposes `opencode-rs upgrade` (alias `update`) and the TUI registers `/update`. The Rust updater resides under `crates/opencode-rs/src/release/` and the TUI integration under `crates/oc-tui/src/app/update.rs`. Existing updater implementation files may be under active development; this document does not certify them as production-ready.

The new `package-release.yml` is an intentionally **manual, non-publishing** GitHub Actions workflow. It packages the CLI and two Bun workers for Linux x86_64 and macOS Apple Silicon into release-candidate archives. It uploads short-lived CI artifacts, not GitHub Releases. The private GitHub repository has not been configured and this workflow has not run on GitHub.

## Release process after first private push

1. Run GitHub CI, security scan, differential parity checks, and package-release workflow on a reviewed commit.
2. Confirm archive contents, platform names, worker executable startup, checksums, and runtime tests on the actual runners.
3. Establish a dedicated Ed25519 release signing key and pin its public key into the distributed updater. Keep the private key in a protected release environment; do not commit it or pass it to untrusted PR workflows.
4. Implement a separate approval-gated publishing workflow to combine all platform artifacts into a single manifest, compute `SHA256SUMS`, sign its exact bytes as expected by `release/archive.rs`, and publish a draft GitHub Release. Verify it end to end before publication.
5. Test `opencode-rs upgrade --check` and `/update` against a controlled signed test release, including rollback and malicious-archive cases.
6. For private repositories, require authenticated access to release metadata and downloads. Never embed a GitHub personal access token in an application binary. For public distribution, use publicly accessible signed releases.

## Versioning

Use a port-specific application version such as `2.6.3-rs.1`, separate from upstream OpenCode compatibility `2.6.3`. `git push` updates source; only a reviewed, signed GitHub Release should become eligible for installation through `/update`.

## Safety and current limitations

- No Git remote, GitHub Release, release-signing key, or live updater acceptance test has been verified yet.
- The release-candidate workflow supports Linux x64 and macOS ARM64 only. Do not advertise Windows or Linux ARM64 artifacts until tested.
- `SHA256SUMS` alone does not authenticate a release; the updater must require a pinned, trusted signing key for production installs.
- Never silently replace Homebrew-managed or other package-manager-owned binaries.
- No automatic update installation should happen without the user's consent.
