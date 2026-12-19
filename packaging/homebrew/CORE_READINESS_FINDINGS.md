# Homebrew Core readiness audit — 2026-12-19

- Candidate formula: `packaging/homebrew/core/opencode-rs.rb.template` (syntax checked with Ruby).
- Intended name: `opencode-rs`; Homebrew Core acceptance is outside repository control.
- Installed Homebrew Bun formula advertised version 1.4.5 at audit time. Local Mac worker compile/smoke tests passed for 1.4.5, but the release tag intentionally builds with Bun 1.4.4. Linux Homebrew build remains unverified.
- Installed Homebrew Rust formula advertised version 1.100.1; repository toolchain pins Rust 1.100.0. Must verify source build under Homebrew's toolchain without modifying release binaries.
- Core formula uses a source archive URL and placeholder SHA256. It is NOT publishable until a stable release is available and checksum, full source build, `brew test`, and `brew audit --new` pass.
- Formula's worker build calls `bun install --frozen-lockfile`; ensure Homebrew policy permits build-time dependencies and network requirements. If offline builds are required, vendor or resource-declare dependencies properly.
- Core does not accept binary-only formulas as a general substitute for a source build. The custom tap is an optional fallback, not a way to claim Homebrew Core acceptance.
- Package-manager-owned binaries must use `brew upgrade opencode-rs`, not the native self-updater.

## Additional release readiness findings

The signed `v2.6.3-rs.1` binary was verified to check an incorrect GitHub release repository (`sphinxid/opencode-rs`); the corrected source is in the pending `2.6.3-rs.2` candidate. Do not claim `/update` is functional in the first release. The current Homebrew custom tap install/test passes on macOS ARM64, but a Homebrew Core source build and audit have not passed.
