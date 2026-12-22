# Release automation

## Status

One-trigger releases are implemented in `.github/workflows/release.yml`:

```
gh workflow run release.yml -f bump=patch
```

Pipeline: version bump (`scripts/bump-version.py`) → full CI at the exact
bump commit (reusable `ci.yml`) → immutable tag → protected production
build/sign/publish (`release-production.yml`, protected by
`production-release`) → distribution (`distribute-release.yml`): npm trusted
publishing (`npm-release`) → isolated install smoke tests (npm + Bun on
Windows x64, Linux x64 and macOS ARM64; Homebrew on macOS) → Homebrew tap formula + website
`releases/latest.json` (both use `distribution-release`, and only update after
smoke passes). The website homepage fetches `releases/latest.json` and only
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
   `release.yml`, environment `npm-release`, with direct `npm publish`
   allowed. The npm job runs in reusable workflows called by `release.yml`,
   and npm validates the caller workflow identity. New trusted publishers may
   default to stage-only; that does not authorize this workflow's direct
   `npm publish`. No long-lived npm token is used; provenance is enabled in
   the workflow.
2. **Cross-repository GitHub App access** — the release workflow uses short-
   lived installation tokens. Configure `OPENCODE_RS_APP_ID` as a repository
   variable and `OPENCODE_RS_APP_PRIVATE_KEY` as a repository secret on
   `Mohak-Singhal/opencode-rust`. Install the app separately on
   `Mohak-Singhal/opencode-rust`, `Mohak-Singhal/homebrew-tap`, and
   `opencode-rs/opencode-rs.github.io`, granting only the Contents access
   needed to commit the source version bump, formula, and website metadata.
   The tap and website jobs request separate repository-scoped tokens for
   their respective owners. No personal access token or long-lived
   distribution token is used.
3. Environments `production-release`, `npm-release`, and
   `distribution-release` (branch policy: main only) already exist. Each
   currently requires its configured reviewer. Preserve these approval gates:
   signing/publication waits at `production-release`, npm publication waits
   at `npm-release`, and tap/website writes wait at `distribution-release`.
   Removing or changing a reviewer is an owner-controlled security-policy
   change in Settings → Environments; it is not part of routine release
   recovery. Signing-key isolation and environment secrets remain scoped.

## Verification evidence (2026-12-21)

### Windows CI scope

- The [Windows x86_64 workflow run 50896388571](https://github.com/Mohak-Singhal/opencode-rust/actions/runs/50896388571)
  passed formatting, workspace Clippy with warnings denied, `cargo check`, the
  full workspace tests, npm packaging unit tests, the release CLI `--version`
  smoke check, both native Bun worker builds, candidate ZIP contents
  verification, and artifact upload. It ran on `windows-latest`, which was
  Windows Server 2025 for this run.
- The uploaded artifact is named
  `windows-x64-release-candidate-unpublished`. This verifies packaging and
  artifact transport; the workflow does not publish a Windows release.
- The workflow runs for pull requests to `main` and supports manual
  `workflow_dispatch` reruns. It is not configured as a required branch
  protection check. Windows ARM64, Windows Server versions other than the
  runner image, and end-user installation on Windows are not covered.

- The first complete production run, [GitHub Actions run 50819427103](https://github.com/Mohak-Singhal/opencode-rust/actions/runs/50819427103),
  passed end to end. CI, release build, signed manifest verification, npm
  publish, Linux/macOS npm and Bun smoke tests, Homebrew smoke, tap update,
  website update, and the final report all succeeded. The `bump` job confirmed
  GitHub App authentication with `OPENCODE_RS_APP_ID=6312202`.
- The original [run 50670781552](https://github.com/Mohak-Singhal/opencode-rust/actions/runs/50670781552)
  did not fail at GitHub App token creation: its bump and tag jobs succeeded.
  The actual failure was npm `E404` on `PUT /opencode-rs`; provenance was
  created, but npm denied publication. The trusted-publisher record had to
  identify the caller workflow `release.yml` (not the reusable
  `distribute-release.yml` workflow). The later successful OIDC publish
  verified the corrected identity.
- [Run 50805029358](https://github.com/Mohak-Singhal/opencode-rust/actions/runs/50805029358)
  then published the npm package with provenance, but both install smoke jobs
  hit npm registry propagation delay. PR #4 added a five-minute visibility
  wait. Run 50819427103 resumed the existing tag and immutable npm version,
  skipped duplicate publication, and completed the remaining distribution
  jobs successfully.
- The published, non-draft GitHub release is `v2.6.3-rs.3`, targeting commit
  `520c80880b9a771baa399435e7122bf920febd5b`. It contains the darwin-arm64
  and linux-x64 archives, `release-manifest.json`, `SHA256SUMS`, and
  `SHA256SUMS.sig`.
- npm `opencode-rs@2.6.3-rs.3` published through GitHub Actions OIDC with
  SLSA provenance. The package's registry shasum is
  `4659b7c93591f88709229577a2f0c2ab46bf833e`. npm visibility can lag a
  successful publish, so the workflow waits five minutes before smoke tests.
  A local npm install and the GitHub Linux/macOS install smoke jobs passed.
- Local Bun 1.4.4 install, lifecycle trust, CLI version, and worker executable
  checks passed; the GitHub Linux/macOS Bun smoke jobs also passed.
- The Homebrew tap formula is at `2.6.3-rs.3` and references both release
  archives. The website's `releases/latest.json` matches the release and
  archive hashes, with `signature_verified` and all four distribution channel
  flags true. Running `scripts/release-distribution.py --version
  2.6.3-rs.3` independently fetched the public release, verified its Ed25519
  signature against the pinned public key, checked the manifest and archive
  checksums, and generated matching distribution metadata.
- To resume this exact immutable release after a partial failure, dispatch
  `release.yml` on `main` with `resume_version=2.6.3-rs.3`. The workflow
  reuses the existing commit/tag and skips already-published npm versions;
  approve the existing `production-release`, `npm-release`, and
  `distribution-release` environment gates when prompted. Each job creates a
  fresh short-lived GitHub App token, so rerunning after a token expires
  obtains a new token; no PAT or persistent installation token is needed.

## Remaining work beyond this release

- Homebrew Core: source formula in `packaging/homebrew/core/` requires a
  completed source build + `brew audit --new` and maintainer acceptance.
  Until then the supported command is
  `brew install Mohak-Singhal/tap/opencode-rs`. See
  `packaging/homebrew/CORE_SUBMISSION.md`.
- Bun users must run `bun pm -g trust opencode-rs` once after install
  (Bun blocks lifecycle scripts by default); document this wherever the
  Bun command is advertised.
