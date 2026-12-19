# Release distribution automation

## Status
Prepared, not yet activated. The new `distribute-release.yml` workflow takes one published stable version and verifies its signed SHA256SUMS and manifest, then (subject to protected environment approval) publishes npm, updates the Homebrew tap, and writes the website's `releases/latest.json`. No release was published by this change.

## One-time configuration
1. In npm's package settings, configure **trusted publishing** for GitHub repository `Mohak-Singhal/opencode-rust`, workflow `distribute-release.yml`, and environment `npm-release`. Keep `npm-release` protected with required reviewers initially. Do not configure a long-lived npm token when trusted publishing works.
2. Configure a scoped GitHub token or GitHub App installation credential as `DISTRIBUTION_REPO_TOKEN` in the protected `distribution-release` environment. It needs Contents: write only on `Mohak-Singhal/homebrew-tap` and `opencode-rs/opencode-rs.github.io`. Never give it access to unrelated repositories. Require reviewers initially.
3. Protect both destination repositories' main branches and configure automation write access. If direct pushes are disallowed, change the workflow to create pull requests rather than bypass protection.
4. Set release workflow permissions to read-only except for specific publishing jobs. Signing remains separately protected by `production-release`.

## Runbook
After the signed GitHub Release is verified and published, trigger `Distribute verified release` with its exact version. The workflow verifies the public release signature and manifest before any downstream job. Publishing jobs are idempotent only for unchanged tap/website metadata; npm refuses an already-published version. On rerun, npm may fail with a duplicate-version error, so check registry status first and skip npm when the exact version already exists.

The website workflow writes machine-readable release metadata; updating the homepage's visible installation status and links requires a separate website UI integration. Homebrew Core is independent and must be submitted/reviewed separately. Bun users may need to trust the package's postinstall script before the signed native bundle can be installed.

## Remaining release gates
- Live clean npm/Bun installs and updater tests on macOS and Linux.
- Live Homebrew tap upgrade and source formula validation.
- Automatic post-publication smoke tests, alerting, and resumable partial failures.
- A single top-level release trigger that performs version bump, CI, tag creation, protected signing and distribution. Current workflow starts after a signed public release.
