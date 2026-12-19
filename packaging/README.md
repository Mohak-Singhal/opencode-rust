# OpenCode Rust distribution channels

All package names are project-based; none uses a personal name. The project is an **independent Rust port** and is not affiliated with the upstream OpenCode project. Keep MIT and upstream MIT notices in all distributions.

| Channel | Status | Required activation |
| --- | --- | --- |
| `install.sh` (curl) | Implemented, **not end-to-end verified** | Publish first signed release and run fresh install tests on Linux x64 and macOS arm64. Installer pins the repository public signing key and verifies signed SHA256SUMS before extracting the exact expected files. |
| npm `opencode-rust` | **Draft, private** | Verify package name ownership/availability; implement signed native postinstall and npm/Bun tests; only then remove `private: true` and publish. |
| Bun `opencode-rust` | **Draft, private** | Shares npm package; verify Bun install behavior separately. |
| Homebrew `opencode-rust/tap` | **Template only** | Create a project-owned GitHub organization/tap; replace placeholders and SHA256 hashes after signed release; run `brew audit` and installation tests. |
| AUR `opencode-rust-bin` | **Template only** | Verify name availability, set project repository URL and release checksum, validate `makepkg`, then submit through authorized AUR account. |

The example `https://opencode-rust.org/install` is **not active** and must not be advertised until the domain is owned, HTTPS is configured, and the installer is deployed. The source repository currently lives under an individual GitHub namespace, but package-facing names and descriptions do not use that name. Moving to a project-owned GitHub organization can remove the personal name from release URLs as well.

The installer currently targets user-owned `~/.local/share/opencode-rust` and links `~/.local/bin/opencode-rs`. It does not install into system directories or overwrite a Homebrew/AUR-managed binary. The CLI and both Bun workers live together in a versioned directory. No installation should be advertised as production-ready before a signed-release end-to-end test.
