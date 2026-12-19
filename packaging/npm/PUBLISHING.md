# npm/Bun release activation

The native bundle is installed inside each package's `native/` directory, not into a shared user-level executable directory. npm/Bun own the launcher; removing the package removes only that package's native bundle. The direct curl installer continues to use the separate user-level directory.

The `publish-npm.yml` workflow is **manual** and gated by the `npm-release` GitHub environment. Configure `NPM_TOKEN` there and protect the environment with required reviewers before invoking it. It refuses draft/prerelease GitHub Releases and requires both platform archives plus signed metadata. Do not use the production signing key for npm publishing.

Before publishing, perform a clean npm global install and Bun global install against the actual signed release on supported macOS and Linux, test `opencode-rs --version`, upgrade and uninstall. Bun may require explicit lifecycle-script trust. Do not publish a package whose postinstall cannot run on supported systems.

The project website lives in `opencode-rs/opencode-rs.github.io`. Its installation status should be updated only after successful publication and verified installs; the source repo workflow does not have organization website write credentials and must not pretend to deploy it.

## Isolated macOS validation (2026-12-19)

- `npm install -g . --prefix <temporary-directory> --ignore-scripts` succeeded; the launcher executed an isolated fixture; `npm uninstall -g` removed the package. These tests intentionally skipped downloading release binaries.
- `BUN_INSTALL=<temporary-directory> bun install -g . --ignore-scripts` succeeded but Bun reported **Blocked 1 postinstall**. The signed installer is therefore not executed by default in this mode. Do not describe a Bun global install as functional until lifecycle trust and a real native download are validated.
- The already published npm registry version remains `0.0.1` pending npm interactive 2FA and verified real installation.

## Version pinning

The package lifecycle installer now pins `OPENCODE_RUST_VERSION` to its own package version instead of silently downloading a newer `latest` release. This avoids mismatches when npm dist-tags and GitHub Releases advance at different times.
