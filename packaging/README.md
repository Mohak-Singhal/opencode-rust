# OpenCode Rust distribution channels

All package names are project-based; none uses a personal name. The project is an **independent Rust port** and is not affiliated with the upstream OpenCode project. Keep MIT and upstream MIT notices in all distributions.

| Channel | Status | Required activation |
| --- | --- | --- |
| `install.sh` (curl) | **Verified** on macOS ARM64 | Signed release `v2.6.3-rs.2` published 2026-12-19; installer pins the repository public signing key and verifies signed SHA256SUMS before extracting. Linux live install still pending CI smoke. |
| npm `opencode-rs` | `2.6.3-rs.1` published; functional pin ships next release | `postinstall` invokes the pinned-key signed native installer. The rs.1 package predates the version-pin fix in HEAD (it downloads `latest`); HEAD pins the bundle to the package version. Next publish uses npm trusted publishing (OIDC) via `distribute-release.yml`. |
| Bun `opencode-rs` | **Verified locally** (macOS) | Shares npm package. Bun blocks the postinstall by default; run `bun pm -g trust opencode-rs` after install (verified 2026-12-20: CLI runs, workers present). |
| Homebrew `Mohak-Singhal/tap/opencode-rs` | **Verified** on macOS ARM64 | Generated from signed releases by `scripts/release-distribution.py`; `brew upgrade` rs.1→rs.2 and `brew test` passed 2026-12-20. Unqualified `brew install opencode-rs` requires Homebrew Core acceptance. |

The example `https://opencode-rust.org/install` is **not active** and must not be advertised until the domain is owned, HTTPS is configured, and the installer is deployed. The source repository currently lives under an individual GitHub namespace, but package-facing names and descriptions do not use that name. Moving to a project-owned GitHub organization can remove the personal name from release URLs as well.

The installer currently targets user-owned `~/.local/share/opencode-rust` and links `~/.local/bin/opencode-rs`. It does not install into system directories or overwrite a Homebrew-managed binary. The CLI and both Bun workers live together in a versioned directory. No installation should be advertised as production-ready before a signed-release end-to-end test.
