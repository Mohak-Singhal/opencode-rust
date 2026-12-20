# Release automation

## Status

One-trigger releases are implemented in `.github/workflows/release.yml`:

```
gh workflow run release.yml -f bump=patch
```

Pipeline: version bump (`scripts/bump-version.py`) → full CI at the exact
bump commit (reusable `ci.yml`) → immutable tag → protected production
build/sign/publish (`release-production.yml`, **the single approval**) →
distribution (`distribute-release.yml`): npm trusted publishing → isolated
install smoke tests (npm + Bun on Linux/macOS, Homebrew on macOS) →
Homebrew tap formula + website `releases/latest.json` (only after smoke
passes). The website homepage fetches `releases/latest.json` and only
advertises channels whose `channels_verified` flag is true.

Routine `bump=patch` increments only the port revision (`2.6.3-rs.2` →
`2.6.3-rs.3`); the upstream OpenCode compatibility version (`2.6.3`) is
unchanged. `upstream-patch` / `upstream-minor` advance the compatibility
target and reset the revision to `rs.1`, also updating the Cargo workspace
version.

## Resume and idempotency

Re-running `release.yml -f bump=patch` after any partial failure is safe:

- Bump already committed ahead of the latest tag → reused (no new commit).
- Tag exists → verified to point at the release commit, never moved.
- Draft/published GitHub Release → assets kept/refreshed only while draft.
- npm version already published → skipped (immutable).
- Tap/website commits are no-ops when metadata is unchanged.

`dry_run=true` runs bump+CI on a scratch branch only — no `main` push, no
tag, no publish — to certify the pipeline before a real release.

Distribution anti-regression: `scripts/release-distribution.py` refuses any
version older than the latest GitHub release or the latest npm version, so
a channel can never move backward. `distribute-release.yml` has no manual
dispatch trigger on purpose: downstream publishing is reachable only
through the production-approved chain.

## One-time configuration (owner actions)

1. **npm trusted publishing** — https://www.npmjs.com/package/opencode-rs/access
   → *Trusted Publisher*: GitHub Actions, organization/user
   `Mohak-Singhal`, repository `opencode-rust`, workflow filename
   `distribute-release.yml`, environment `npm-release`. No long-lived npm
   token is used; provenance is enabled in the workflow.
2. **Distribution credentials** — the tap (`Mohak-Singhal/homebrew-tap`,
   personal account) and the website (`opencode-rs/opencode-rs.github.io`,
   organization) sit in different ownership boundaries, so two scoped
   credentials may be required:
   - `TAP_REPO_TOKEN`: fine-grained PAT (https://github.com/settings/personal-access-tokens/new),
     Contents read/write on `Mohak-Singhal/homebrew-tap` only.
   - `WEBSITE_REPO_TOKEN`: token/App installation with Contents
     read/write on `opencode-rs/opencode-rs.github.io` only (organization
     policy may require an org GitHub App instead of a personal PAT).
   Store both in the `distribution-release` environment
   (https://github.com/Mohak-Singhal/opencode-rust/settings/environments).
   A single `DISTRIBUTION_REPO_TOKEN` covering both repositories also
   works if GitHub permits it; the workflow falls back to it.
3. Environments `production-release`, `npm-release`, and
   `distribution-release` (branch policy: main only) already exist.
   **Current state: all three still require reviewers** (removing them is
   a UI-only change; the REST API cannot edit protection rules). Target
   state is a single approval at `production-release`: distribution is
   `workflow_call`-only, reachable solely through the production-approved
   chain, so downstream reviewers are redundant once removed in
   Settings → Environments → `npm-release` / `distribution-release` →
   remove *Required reviewers*. Until then a release needs up to three
   approvals (production, npm, distribution) — safe, just slower.
   Signing-key isolation and per-environment secrets are unaffected.

## Verification evidence (2026-12-20, local)

- `scripts/bump-version.py` tests 3/3; `release-distribution.py` verified
  signed `v2.6.3-rs.2` and generated the tap formula (Ruby syntax OK).
- Homebrew: `brew upgrade` rs.1 → rs.2 from the generated formula and
  `brew test` passed on macOS ARM64 (before the tap push).
- Bun: `bun install -g opencode-rs` blocks the postinstall by design;
  `bun pm -g trust opencode-rs` runs it and the CLI works. Note the
  published `2.6.3-rs.1` npm package predates the postinstall version pin
  (HEAD fixes it: the bundle downloaded is pinned to the package version);
  this ships with the first trusted-publishing release.

## Remaining gates

- First real run of `release.yml` (dry-run certified locally; a full
  `dry_run=true` run on GitHub is the pre-release check).
- Linux Homebrew install test (CI smoke is macOS for Homebrew; the Linux
  archive SHA is verified against the signed manifest).
- Homebrew Core: source formula in `packaging/homebrew/core/` requires a
  completed source build + `brew audit --new` and maintainer acceptance.
  Until then the supported command is
  `brew install Mohak-Singhal/tap/opencode-rs`. See
  `packaging/homebrew/CORE_SUBMISSION.md`.
- Bun users must run `bun pm -g trust opencode-rs` once after install
  (Bun blocks lifecycle scripts by default); document this wherever the
  Bun command is advertised.
