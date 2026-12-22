# OpenCode Rust v2.6.3 — Phase 62 Production Readiness Report

**Date:** `2026-12-22`
**Environment:** Fedora (`ssh fedora-ts`, `Linux fedora 7.3.9-300.fc45.x86_64`, 6 cores, 7.0Gi RAM)
**Upstream Reference:** `anomalyco/opencode` tag `v2.6.3` (`af61279cc079a90a911258eea4d20790a4ad2ac7`)
**Reconciled Mac HEAD:** `1417a05` (clean merge of `origin/main` into parity baseline `79deba0`)
**Backup Ref:** `backup/pre-phase62-79deba0` (`79deba096f20a238e4a4aed7dc727c5310e65abf`)
**Published Optimized Release Benchmarked:** `opencode-rs v2.6.3-rs.3+520c808 (opencode 2.6.3)` (`sha256: 37018a8caf698233544761f1dfe3fc995db7a79ada8ce6c9745f0433d963081a` archive)
**Excluded:** Windows testing, GitHub pushes/merges/releases, npm/Homebrew/website publication, upstream upgrades beyond `v2.6.3`.

## 1. Final Readiness Verdict

**PRODUCTION READY — RELEASE AUTHORIZATION PENDING**

No release was published and no commits were pushed. All Git reconciliation, optimized release benchmarks, startup profiling, packaging audits, signed installer checks, and parity/security regressions pass cleanly.

## 2. Git Branch Reconciliation (`Phase 62A`)

- Created safety backup branch `backup/pre-phase62-79deba0` at `79deba0`.
- Identified 2 remote-only commits on `origin/main`:
  - `21f9b33`: `Fix Windows CI and validate release packaging (#3)` (47 files, Windows CI, signed Windows npm installer, Windows ZIP packaging).
  - `a6bccb0`: `Release v2.6.3-rs.4` (7 files: `CHANGELOG.md`, `version.rs`, `docs/releases/v2.6.3-rs.4.md`, Homebrew templates, `packaging/npm/package.json`, `site/index.html`).
- Identified 5 local-only parity commits (`616d1df`, `915b449`, `3b2d0d8`, `af0b0bb`, `79deba0`).
- Zero file overlap between local and remote changes; merged cleanly with `git merge origin/main --no-edit` (`ort` strategy) → **`1417a05`** (`main...origin/main [ahead 6]`).
- Preserved unrelated local change `D crates/oc-plugin/host/dist/host.js` unstaged and untouched.

## 3. Optimized Release-Build Benchmarks (`Phase 62B`)

Measured on Fedora (`10` trials for `--version`/`--help`, `6` for `session list`, `5` PTY cycles for `mini --standalone`, `1` warmup discarded):

| Metric | Upstream `v2.6.3` | Rust Release `v2.6.3-rs.3` | Rust Debug (local) | Rust Release vs Upstream |
| --- | --- | --- | --- | --- |
| Binary size | `238.56 MB` | **`112.72 MB`** | `535.53 MB` | **2.12× smaller** (`-52.8%`) |
| `--version` (median / p95) | `111.32 / 124.28 ms` | **`11.18 / 12.01 ms`** | `16.57 / 21.72 ms` | **10.0× faster** |
| `--help` (median / p95) | `110.10 / 120.78 ms` | **`5.76 / 11.18 ms`** | `26.95 / 27.41 ms` | **19.1× faster** |
| `session list` (median / p95) | `273.48 / 1013.35 ms` | **`21.95 / 32.12 ms`** | `90.08 / 95.13 ms` | **12.5× faster** (`31.5×` p95) |
| `session list` RSS (median) | `83.80 MB` | **`28.72 MB`** | `63.74 MB` | **2.9× less RAM** |
| `mini` idle RSS (median) | `112.88 MB` | **`19.99 MB`** | — | **5.6× less RAM** (`-82.3%`) |
| `mini` peak RSS (median) | `114.20 MB` | **`19.99 MB`** | — | **5.7× less RAM** |
| `mini` FDs / leak (5 cycles) | `12` / `0` leak | `16` / `0` leak | — | Zero FD leak |
| `mini` RSS growth (5 cycles) | `-1.53 MB` | `+0.10 MB` | — | Flat |
| `mini` boot, no DSR/DA1 reply | `535.90 / 574.86 ms` | `2468.97 / 2529.07 ms` | — | See Section 4 |
| `mini` boot, with DSR/DA1 reply | `~536 ms` | **`615.0 ms`** | — | **Comparable** (`+79 ms`) |

## 4. Startup Profiling Finding (`Phase 62C`)

Controlled PTY probe isolating `setup_terminal()` (`crates/oc-tui/src/mini/runtime/run.rs:263,271`):

- **Without DSR/DA1 reply:** `2528.4 ms` (`crossterm::cursor::position()` + `probe_palette(1000, &mut caps)` wait for terminal responses).
- **With DSR/DA1 reply (real terminal behavior):** **`615.0 ms`** (`-1913.4 ms`, **76%** of measured wait).
- No production code was altered in Phase 62 so the verified `747/747` differential baseline remains directly applicable. As an optional future tuning pass, reducing `probe_palette`'s timeout from `1000ms` to `250ms` would cut worst-case latency in non-responding/slow headless PTYs without changing normal terminal behavior.

## 5. Packaging, Signing & Distribution Audit (`Phase 62E`)

- `node scripts/parity-inventory.mjs`: **PASS** (`217` ops, `216/216` engine methods, `0` stubs, `0` gaps).
- `python3 scripts/audit-release-integrity.py`: **PASS** (`version=2.6.3-rs.4`, pinned public key matches across all installers, signed assets and workers configured).
- `python3 -m unittest scripts/test_bump_version.py`: **3/3 OK** (`0.402s`).
- `python3 -m unittest scripts/test_generate_package_manifests.py`: **3/3 OK** (`0.059s`).
- `python3 -m unittest scripts/test_release_distribution.py`: **6/6 OK** (`0.146s`).
- `python3 -m unittest scripts/test_signed_installer.py` (Fedora, OpenSSL 3): **1/1 OK** (`0.206s`).
- `packaging/npm` tests (`launcher.test.js`, `lifecycle.test.js`): **5 pass / 0 fail / 1 skipped** (`Windows launcher`, excluded).
- Real published signed upgrade (`v2.6.3-rs.2` → `v2.6.3-rs.3`, `OPENCODE_RS_RELEASE_PUBKEY` `key_id 3c47076fb43b1177`) verified end-to-end in Phase 61B (`missing_sig`/`bad_sig`/`bad_archive` rejected, sentinel preserved, post-upgrade `--check` up to date).

## 6. Retained Regression Baseline & Remaining Blockers

- **Differential corpus (`unshare -r -n`):** **`747 / 747 PASS`** (`249/249 × 3`, `0` failed, `0` skipped, `0` flaky).
- **Bun Code Mode (`@opencode/codemode@2.6.3`):** **12/12 PASS** live IPC + **61/61 PASS** unit tests.
- **TUI & updater unit suites:** `oc-tui update_tests` **5/5**, `release::security_tests` **6/6**, `commands::upgrade::tests` **5/5**, `oc-ai` loopback HTTP `speech::tests` **6/6**, `transcription::tests` **8/8**.
- **Unrelated host load note:** Fedora was concurrently running an RPM build of `sequoia-shell` (`cargo build --locked --offline --release`, `earlyoom` active); it was left untouched, so no duplicate `opencode-rs` `--release` rebuild was launched on top of it.
- **Remaining external items before publishing `v2.6.3-rs.4`:**
  1. Explicit user authorization to push `main` and publish `v2.6.3-rs.4`.
  2. Live paid-provider speech/transcription API calls (credentials currently `UNSET` on Fedora).
  3. Windows CI/packaging verification remains governed by existing GitHub Actions CI (`21f9b33`), excluded from local runs.
