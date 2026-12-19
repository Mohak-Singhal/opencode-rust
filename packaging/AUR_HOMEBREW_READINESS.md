# Arch AUR and Homebrew packaging readiness

This repository prepares **two AUR variants** and **one Homebrew tap formula**:

- `opencode-rust-bin`: `packaging/aur/PKGBUILD.template` (precompiled Linux x64 archive).
- `opencode-rust`: `packaging/aur/PKGBUILD.source.template` (build from tagged source, Rust + Bun 1.4.4).
- `opencode-rust` Homebrew formula: `packaging/homebrew/opencode-rust.rb.template` (macOS arm64 and Linux x64 archives).

The executable remains `opencode-rs`; the package names are not executable names. AUR variants conflict with each other.

## Why packages are not yet published

The local Git repository has no fetched release tags. The release-candidate workflow uploads CI artifacts but **does not create a public GitHub Release**. The binary and Homebrew manifests require the exact immutable GitHub Release archives and their verified SHA-256 checksums. Never substitute `SKIP` for release archive checksums.

The current build scripts require **Bun 1.4.4** for worker compilation. The source AUR package must not be published until this dependency is reproducible on a clean Arch environment.

The current Mac environment does not have Homebrew or Arch `makepkg` installed, so `brew audit`, `brew install`, `makepkg`, `namcap`, `paru -S`, and package upgrades/uninstalls have **not** been validated.

## Generate release manifests

Once both signed, publicly accessible release archives exist for the same version:

```sh
python3 scripts/generate-package-manifests.py \
  --version 2.6.3-rs.1 \
  --linux-archive /path/to/opencode-rs-v2.6.3-rs.1-linux-x64.tar.gz \
  --mac-archive /path/to/opencode-rs-v2.6.3-rs.1-darwin-arm64.tar.gz \
  --output /tmp/opencode-rust-packages
```

The generator validates expected archive contents and computes SHA-256 from the real archives. It refuses incomplete archives.

Next, on an authorized Arch test host: run `makepkg --verifysource`, `makepkg -si`, `namcap`, CLI and worker smoke tests, upgrade/uninstall tests, and generate `.SRCINFO` with `makepkg --printsrcinfo`. For Homebrew, create a tap repository containing `Formula/opencode-rust.rb`, run `brew audit --strict`, `brew install --build-from-source` where appropriate, test `brew install <tap>/opencode-rust`, and uninstall/reinstall.

**Publishing** to AUR or creating the tap repository is a separate external action; it requires a verified release and the relevant account authorization.
