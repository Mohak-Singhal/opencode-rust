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

The v2.6.3-rs.1 GitHub tag source tarball was downloaded and hashed on 2026-12-19: `e627356a17ad0560b57b72599c7df277799834bcb2a778e0244e4cb7489f6caa`. The Core candidate includes this checksum and a patch for the release tag's Bun 1.4.4 pin to allow the separately validated 1.4.5. **No successful Homebrew Core source build/audit has been recorded.**

The custom tap has a published binary formula for `opencode-rs`, and `brew fetch` passed on macOS ARM64. This does not imply acceptance into Homebrew Core.
