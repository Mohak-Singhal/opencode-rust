# npm/Bun release activation

The native bundle is installed inside each package's `native/` directory, not into a shared user-level executable directory. npm/Bun own the launcher; removing the package removes only that package's native bundle. The direct curl installer continues to use the separate user-level directory.

Publishing runs through `distribute-release.yml` (called by the protected production chain) using npm **trusted publishing (OIDC + provenance)** in the `npm-release` environment — no long-lived `NPM_TOKEN`. Configure the trusted publisher on npmjs.com for workflow `distribute-release.yml` / environment `npm-release` (see `docs/RELEASE_AUTOMATION.md`). `publish-npm.yml` remains a manual fallback gated by the same environment; it refuses draft/prerelease GitHub Releases and requires both platform archives plus signed metadata. Do not use the production signing key for npm publishing.

Before publishing, perform a clean npm global install and Bun global install against the actual signed release on supported macOS and Linux, test `opencode-rs --version`, upgrade and uninstall. Bun may require explicit lifecycle-script trust. Do not publish a package whose postinstall cannot run on supported systems.

The project website lives in `opencode-rs/opencode-rs.github.io`. Its installation status should be updated only after successful publication and verified installs; the source repo workflow does not have organization website write credentials and must not pretend to deploy it.

## Isolated macOS validation (2026-12-19)

- `npm install -g . --prefix <temporary-directory> --ignore-scripts` succeeded; the launcher executed an isolated fixture; `npm uninstall -g` removed the package. These tests intentionally skipped downloading release binaries.
- `BUN_INSTALL=<temporary-directory> bun install -g . --ignore-scripts` succeeded but Bun reported **Blocked 1 postinstall**. The signed installer is therefore not executed by default in this mode. Do not describe a Bun global install as functional until lifecycle trust and a real native download are validated.
- The npm registry now serves `2.6.3-rs.1` under `latest`. This confirms publication, **not** successful native installation; the first real isolated install timed out and did not leave a working native binary. Do not claim live installation success.

## Version pinning

The package lifecycle installer now pins `OPENCODE_RUST_VERSION` to its own package version instead of silently downloading a newer `latest` release. This avoids mismatches when npm dist-tags and GitHub Releases advance at different times.

## Release workflow guard

The manually approved publishing workflow explicitly sets `--tag latest`, because npm otherwise rejects the `-rs.N` prerelease-style semver without a tag. Do not publish the next npm version until its corresponding signed release and real install tests pass.

## Live validation (2026-12-20)

- Bun (macOS ARM64, isolated `BUN_INSTALL`): `bun install -g opencode-rs@2.6.3-rs.1` reported the blocked postinstall; `bun pm -g trust opencode-rs` executed it and `opencode-rs --version` ran successfully. This also exposed that the published rs.1 package's installer does not pin its version (it downloaded the then-latest signed bundle) — fixed in HEAD (`OPENCODE_RUST_VERSION` pin + ownership marker) and shipping with the next npm release.
- The CI `smoke` job in `distribute-release.yml` now performs isolated npm/Bun installs (and a Homebrew formula install on macOS) after every npm publication and blocks tap/website updates until they pass.
