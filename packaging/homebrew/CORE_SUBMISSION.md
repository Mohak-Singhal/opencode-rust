# Homebrew Core submission for `brew install opencode-rs`

Status: **not submitted**. This document is a submission checklist, not evidence of acceptance.

The source repository remains in the existing personal GitHub account. The organization is used only for the website. Homebrew Core must accept the formula before the short installation command works on fresh machines.

## Required release gates

1. Complete and verify GitHub-hosted CI for the exact release commit.
2. Publish a signed, stable source release/tag. Never insert placeholder hashes into a pull request.
3. Bun 1.4.5 worker compile/smoke checks passed on macOS ARM64; revalidate against the installed Homebrew Bun version and Linux before submission. Future Bun versions remain unverified.
4. Verify source-build compatibility with Homebrew's supported macOS/Linux environments. A binary-only formula is not a Homebrew Core substitute.
5. Generate a real source archive SHA-256 and validate the archive contents.
6. Install from the formula in a clean Homebrew environment, run `brew test` and `brew audit --new --formula`.
7. Submit a pull request to `Homebrew/homebrew-core` as `Formula/o/opencode-rs.rb` and respond to maintainers' review. Approval is not guaranteed.
8. Verify `brew install opencode-rs` on a clean machine after merge.

The candidate formula lives in `packaging/homebrew/core/opencode-rs.rb.template`. It is intentionally **not publishable** with its placeholder hash and unverified Bun dependency. The existing `homebrew-tap` is a separate fallback distribution channel.

## Current source archive

The v2.6.3-rs.1 GitHub tag source tarball was downloaded and hashed on 2026-12-19: `e627356a17ad0560b57b72599c7df277799834bcb2a778e0244e4cb7489f6caa`. **No successful Homebrew Core source build/audit has been recorded.**

Update (2026-12-20): `scripts/bump-version.py` now resets the template SHA-256 to `REPLACE_WITH_VERIFIED_SOURCE_SHA256` on every bump (the hash is only known after the tag exists). The obsolete Bun-pin `inreplace` was removed: tagged worker scripts accept Bun 1.4.4/1.4.5 natively. Remaining known audit risks: build-time network (`bun install --frozen-lockfile` in worker scripts vs Homebrew's offline audit), Rust toolchain pin (`rust-toolchain.toml` 1.100.0 vs Homebrew Rust), missing `livecheck`, and only a `--version` test block. Local audit (2026-12-20, `brew audit --strict --new`, rs.2 tarball SHA `fd443380...`): fixed dependency order and long lines; remaining findings are the `cargo install *std_cargo_args` style suggestion (needs the source-build test below), repository notability (<75 stars/<30 forks — external, cannot be fabricated), and two local-environment artifacts (this Mac's homebrew-core clone has no `rust`/`bun` formula files). The custom-tap formula passes `brew audit --strict` clean.

Prepare the submission by, on a Fedora/Linux x64 machine: download the tag tarball, record its SHA-256 in the template, `brew audit --new --formula` the formula in a local core tap, fix findings, run the source build + `brew test opencode-rs`, then open the PR. Avoid heavy source builds on the Mac M1 (per project constraint).

The custom tap (`brew install Mohak-Singhal/tap/opencode-rs`) is the supported channel until Core acceptance: `brew upgrade` rs.1 → rs.2 and `brew test` passed on macOS ARM64 on 2026-12-20. This does not imply acceptance into Homebrew Core, and `brew install opencode-rs` must not be advertised as working until gate 8 passes.
