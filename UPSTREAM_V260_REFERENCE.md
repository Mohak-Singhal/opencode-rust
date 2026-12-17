# Upstream OpenCode v2.6.0 Reference

- **Upstream repository:** `https://github.com/anomalyco/opencode.git`
- **Reference tag:** `v2.6.0` (released 2026-12-17)
- **Verified commit SHA:** `9399e28ed575268f8fedd04d790b7c32c0352b54`
- **Reference checkout (Fedora):** `/home/fefora/oc-ref-260` (shallow `--depth 1 --branch v2.6.0 --single-branch`, 447 MB, separate from `oc-port` and legacy `oc-ref-251`)
- **Legacy v2.5.1 checkout (Fedora):** `/home/fefora/oc-ref-251` (`d98c6c183c72d0f9aa66108721b2a27c04936df2`)
- **Legacy v2.4.6 checkout (Mac):** `/Users/mohaksinghal/oc-ref-246` (not used for v2.6.0)
- **Rust port repo (Mac):** `/Users/mohaksinghal/Documents/GitHub/opencode-rust` (branch `main`, HEAD `de084261d8534e884659991bb3c509cbc7df4c7a` before v2.6.0 work; renamed from `cli agent `)
- **Rust port working tree (Fedora):** `/home/fefora/oc-port` (not a git repo)

## Repository Integrity Baseline (2026-12-17)

- **Mac `crates/ocd/`:** Contains only ignored Python bytecode `crates/ocd/tests/golden/__pycache__/wizard_record.cpython-314.pyc` left from pre-rename `ocd` binary. Preserved, not tracked.
- **Mac `target` symlink:** Points to `/Volumes/WD-SN770/codex-cache/opencode-rust/build-target` (external volume currently unavailable).
- **Fedora disk:** Cleared 28 GB `target/debug/incremental` cache (non-destructive); `/home` freed from 816 MB (100%) to 22 GB (76% used).
- **Toolchain (Fedora):** `rustc 1.100.0`, `cargo 1.100.0`, `bun 1.4.4`, `node v22.23.4`, `python3 3.15.3`, `git 2.56.1`.

## OpenAPI Contract Diff (`assets/openapi.json` vs `oc-ref-260/packages/protocol/openapi.json`)

- **Port (v2.5.1):** 212 operations
- **Upstream (v2.6.0):** 217 operations (**+5 added, 0 removed**)

### Added operations
1. `GET    /api/experimental/session/{sessionID}/asset` (`experimental.session.asset`)
2. `PATCH  /api/experimental/automation/{automationID}` (`experimental.automation.update`)
3. `POST   /api/experimental/generate/speech` (`experimental.generate.speech`)
4. `POST   /api/experimental/generate/transcription` (`experimental.generate.transcription`)
5. `POST   /api/experimental/location/scratch` (`experimental.location.scratch`)

## Desktop / Web-Only Scope (Out of CLI/TUI/Server Port)

The following v2.6.0 features belong to the separate Rune native Desktop and WebAssembly Web UI rewrite and are classified separately from CLI/TUI/server parity:
- Rune native Desktop app (Metal/DX12/Vulkan/CPU) replacing Electron
- Embedded WebAssembly Rune Web UI (`packages/desktop/apps/web`)
- Psychoscript GUI plugins (`./gui-experimental`, `plugin.toml`, 19 contribution points, 15 slots)
- Built-in sandboxed browser engine with tab mute controls and H.264/AAC/HEVC playback
- Tab tear-out, reopen closed windows/tabs, navigation Sidebar/Tabs UI, Ghostty-VT, Hex voice dictation, Office/PDF GPU previews, delta AppImage/Windows installers, `rune-ui` blocks
