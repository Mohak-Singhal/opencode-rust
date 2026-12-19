# OpenCode Rust v2.6.3 — Phases 1–3 Acceptance Report

- **Date**: `2026-12-19`
- **Pinned Upstream Commit**: `af61279cc079a90a911258eea4d20790a4ad2ac7` (`v2.6.3`)
- **Rust Commit Tested**: `6e224f05f682950e02e308c2873ca86cf5f7fab7` (`main`)
- **Release Target**: `2.6.3-rs.1`

## Acceptance Summary

| # | Criterion | Classification | Evidence |
| --- | --- | --- | --- |
| 1 | Pinned upstream commit verified | PASS | `v2.6.3` (`af61279cc079a90a911258eea4d20790a4ad2ac7`) |
| 2 | Rust baseline checks on macOS (`2026-12-19`) | PASS | `parity-inventory.mjs` (217 ops, 216/216 methods, 0 stubs), `gen.py --check`, `run.mjs --selftest`, `cargo fmt --all -- --check` |
| 3 | Feature inventory matrix (22 areas) | PASS | `docs/parity/V263_CAPABILITY_MATRIX.md` (17 VERIFIED, 2 IMPLEMENTED BUT UNVERIFIED, 2 PARTIAL, 1 INTENTIONALLY DIFFERENT, 0 MISSING) |
| 4 | Differential test counts | PARTIAL | 249 JSON cases present; `--selftest` passed on Mac (`2026-12-19`); prior Fedora composite 249/249 (`2026-12-18`) |
| 5 | Three consecutive uninterrupted differential runs | BLOCKED | Fedora host (`https://fedora.tailb05b19.ts.net`) returned `502 Bad Gateway` on `2026-12-19` |
| 6 | Real-world workflows A–H (end-to-end) | PARTIAL / BLOCKED | Unit/integration evidence strong; live Workflows A/B/G not executed in this session |
| 7 | macOS results | PARTIAL | Baseline scripts & `fmt` PASS (`2026-12-19`); prior `release::security_tests` 6/6 PASS |
| 8 | Fedora results | BLOCKED | Endpoint offline (`502 Bad Gateway`) on `2026-12-19`; prior `2026-12-18/19` run passed fmt/check/clippy/audit and 2478 composite tests |
| 9 | Defects fixed | PASS | Prior fixes preserved (`f731ca0` stale `oc-tools` tests, `keymap::tests::format`, `websearch` `requiresKey: true`, `machine_update` `2.6.3` mocks, Bifrost/Kong/Portkey runtime builders) |
| 10 | Known limitations | Documented | `@opencode/codemode` Bun worker pinned at `2.5.1` vs `2.6.3`; Windows build unverified; Rune Desktop/Web UI out of scope |
| 11 | Remaining parity gaps | Documented | Live LSP differential suite, multimodal speech/transcription live payload tests, 3-run uninterrupted differential sweep, live TUI workflow capture |
| 12 | Replacement-readiness verdict | **PARTIAL (Not yet 100% live-validated)** | Strong unit, API, and prior composite differential evidence (`216/216` engine methods, `0` stubs, `249/249` prior composite). Final sign-off awaits restoring Fedora connectivity for the 3 consecutive differential runs and executing live Workflows A–H + TUI automation. |

## Deliverables Created

- `docs/parity/V263_CAPABILITY_MATRIX.md`
- `docs/parity/V263_DIFFERENTIAL_REPORT.md`
- `docs/parity/V263_REAL_WORLD_VALIDATION.md`
- `docs/parity/V263_PHASES_1_3_ACCEPTANCE.md`

No push, release tag, release publication, or history rewrite was performed.
