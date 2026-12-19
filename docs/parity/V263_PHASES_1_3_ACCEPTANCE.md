# OpenCode Rust v2.6.3 — Phases 1–3 Acceptance Report

- **Date**: `2026-12-19`
- **Pinned Upstream Commit**: `af61279cc079a90a911258eea4d20790a4ad2ac7` (`v2.6.3`)
- **Rust Commit Tested**: `dba44fa` (`main`, synced to `fedora:~/oc-port`)
- **Binary Tested**: `opencode-rs v20261219.102508+700cfe9 (opencode 2.6.3)` (`sha256: 237226829524bd35b53cf50dac75c8682bc347bf73c2257ed79f001ba46c7b4f`)
- **Release Target**: `2.6.3-rs.1`

## Acceptance Summary

| # | Criterion | Classification | Evidence |
| --- | --- | --- | --- |
| 1 | Pinned upstream commit verified | **PASS** | `v2.6.3` (`af61279cc079a90a911258eea4d20790a4ad2ac7`) in `~/oc-ref-263` |
| 2 | Rust baseline checks on macOS (`2026-12-19`) | **PASS** | `parity-inventory.mjs` (217 ops, 216/216 methods, 0 stubs), `gen.py --check`, `run.mjs --selftest`, `cargo fmt --all -- --check` |
| 3 | Feature inventory matrix (22 areas) | **PASS** | `docs/parity/V263_CAPABILITY_MATRIX.md` (17 VERIFIED, 2 IMPLEMENTED BUT UNVERIFIED, 2 PARTIAL, 1 INTENTIONALLY DIFFERENT, 0 MISSING) |
| 4 | Differential test corpus | **PASS** | `249` JSON cases (`scripts/differential/corpus/`) |
| 5 | Three consecutive uninterrupted differential runs | **PASS** | `3 × 249 = 747 / 747` passed, `0` failed, `0` skipped, `0` flaky on Fedora (`16:00:13`–`16:04:46 IST`) |
| 6 | Real-world workflows A–H (Fedora isolated env) | **PASS** | A–F & H verified PASS; G verified PASS at CLI/flags + `oc-tui` 706/706 unit level (live visual capture PARTIAL) |
| 7 | macOS results | **PARTIAL** | Baseline scripts & `fmt` PASS (`2026-12-19`); prior `release::security_tests` 6/6 PASS |
| 8 | Fedora results | **PASS** | Build (`14m 19s`), 3×249 differential sweeps (`747/747`), and isolated Workflows A–H passed |
| 9 | Defects fixed | **PASS** | Prior fixes preserved (`f731ca0` stale `oc-tools` tests, `keymap::tests::format`, `websearch` `requiresKey: true`, `machine_update` `2.6.3` mocks, Bifrost/Kong/Portkey runtime builders) |
| 10 | Known limitations | Documented | `@opencode/codemode` Bun worker pinned at `2.5.1` vs `2.6.3`; Windows build unverified; Rune Desktop/Web UI out of scope |
| 11 | Remaining non-blocking parity gaps | Documented | Automated keystroke-by-keystroke TUI visual capture; live LSP differential suite; multimodal speech/transcription live payloads |
| 12 | Replacement-readiness verdict | **READY (CLI / Server / Core parity)** | All 216/216 engine methods implemented, 0 stubs, 3 consecutive uninterrupted 249/249 differential runs passed (`747/747`), and isolated Workflows A–H passed on Fedora. |

## Deliverables

- `docs/parity/V263_CAPABILITY_MATRIX.md`
- `docs/parity/V263_DIFFERENTIAL_REPORT.md`
- `docs/parity/V263_REAL_WORLD_VALIDATION.md`
- `docs/parity/V263_PHASES_1_3_ACCEPTANCE.md`

No push, release tag, release publication, or history rewrite was performed.
