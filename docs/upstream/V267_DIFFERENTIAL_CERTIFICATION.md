# OpenCode v2.6.7 Differential Certification (Phase 69H)

- **Date**: 2026-12-22
- **Upstream `v2.6.7` reference binary**: `/home/fefora/oc-ref-267/packages/cli/dist/cli-linux-x64/bin/opencode` (`e78283a2217c8c7501c5b45a4687ab1781f8e8c2`, `250,820,784 B` / `240 MB`, SHA-256 `5766e4d8450e53778d3c6225d51e34a19c88177136378c005c2533be6fcc071a`, built with `--single --skip-install --skip-web-ui`)
- **Rust `v2.6.7`-parity release binary**: `/home/fefora/oc-p66/target/release/opencode-rs` (`lto = "fat"`, `codegen-units = 1`, `strip = true`, `116,751,688 B` / `112 MB`, SHA-256 `8cc34521c8cd1d56cb88946dcda67ab48987d4d281546c0fbafb5a534bd74b90`, version string `opencode-rs v20261222.160900+8e6a69b (opencode 2.6.3)`)
- **Rust branch**: `parity/opencode-v2.6.7-wave1` (`baca2d0`, synced to `/home/fefora/oc-p68-w1`)
- **Harness**: `/tmp/p69_cert_bench_auth.py` → `/tmp/p69_cert_bench_auth.json` on Fedora (`ssh fedora-ts`), ephemeral loopback ports and isolated temp `HOME`/`XDG_*` per run (port `127.0.0.1:8080` untouched).
- **Verdict**: **PASS (3× consecutive authenticated differential runs + targeted Fedora unit/check suites)**

## 3× Consecutive Authenticated Differential Runs (`upstream_v267` vs `rust_v267_parity`)

| Check | Upstream `v2.6.7` (Runs 1–3) | Rust `opencode-rs` (Runs 1–3) | Parity Result |
|---|---|---|---|
| Unauth `GET /api/info` | `401` (`64 B`) ×3 | `401` (`64 B`) ×3 | **PASS** (exact status & body size) |
| Auth `GET /api/info` | `200` (`178 B`) ×3 | `200` (`156 B`) ×3 | **PASS** (same JSON keys; version string `2.6.3` vs detached `0.0.0`) |
| `GET /api/session` | `200` (`50 B`) ×3 | `200` (`50 B`) ×3 | **PASS** (exact byte count) |
| `POST /api/session` | `200` (`has_id: true`) ×3 | `200` (`has_id: true`) ×3 | **PASS** |
| `GET /api/session/{id}` | `200` ×3 | `200` ×3 | **PASS** |
| `GET /api/session/{id}/permission` | `200` ×3 | `200` ×3 | **PASS** |
| `DELETE /api/session/{id}` | `204` ×3 | `204` ×3 | **PASS** |
| `GET /api/experimental/job` | `200` (`11 B`) ×3 | `200` (`11 B`) ×3 | **PASS** (exact byte count) |
| `POST /api/experimental/job/job_nonexistent/cancel?quiet=true` | `204` ×3 | `204` ×3 | **PASS** |
| `GET /api/event` (`Accept-Encoding: gzip`) | `200`, `gzip`, `no-cache, no-transform`, `133–136 B` ×3 | `200`, `gzip`, `no-cache, no-transform`, `133–136 B` ×3 | **PASS** (`server.connected` decoded cleanly on all 3 runs) |

## Verified Unit & Check Suites on Fedora (`/home/fefora/oc-p68-w1`)

| Suite | Commit | Result |
|---|---|---|
| Phase 68 TUI (Theme picker + Session rename vs `v2.6.3`) | `9733791` | **PASS** (`V263_PHASE_68_FINAL_TUI_CERTIFICATION.md`) |
| Wave 1 P0 unit tests (`#64886`, `#72662`, `#74368`, `#73106`, `#73539`) | `9733791` | **59/59 PASS** |
| `#71528` `persistent_shell_ids_filters_running_shells_since_prompt` | `5fe3de0` | **1/1 PASS** (`0.00s`) |
| `#71864` `cargo check -p oc-backend` | `5fe3de0` | **PASS** (`5m 24s`) |
| `#72725` `oc-server --lib etag` | `d2b2127` | **4/4 PASS** (`0.01s`) |
| `#72717` `oc-server --lib sse_gzip` | `b2c424c` | **3/3 PASS** (`0.00s`) |
| `#72418` `oc-tools --lib read` | `5d18fe5` | **37/37 PASS** (`3.48s`) |
| `#72433` `oc-tools --lib shell` | `5d18fe5` | **72/72 PASS** (`3.24s`) |
| `#73058`/`#73079` `oc-ai --lib google_ai_plan` | `72a2121` | **4/4 PASS** (`0.02s`) |
| `#72762` `oc-ai --lib copilot` | `f8c4bcc` | **9/9 PASS** (`0.00s`) |
| `#65524`/`#72657` `oc-tools --lib tool_output` | `d397094` | **10/10 PASS** (`0.01s`) |
| `#72241` `oc-core --lib claude_agent::stream` | `4ca61a1` | **3/3 PASS** (`0.00s`) |
| `#71897` `locale::tests::cache_hit_percent_matches_upstream` + `cargo check -p oc-tui` | `80f99e8` | **1/1 PASS** + check **PASS** (`1m 34s`) |
| `#72688` `generate::transcription_tests` | `e1b1348` | **2/2 PASS** (`0.00s`) |
| `#70566` `oc-ai --lib catalog::models_dev` | `1c600eb` | **6/6 PASS** (`15.17s`) |
| `#71471`/`#72910` `cargo check -p oc-tui` | `098ea60` | **PASS** (`15.02s`) |
| `job.cancel` `quiet` `cargo check -p oc-backend` | `98f06fb` | **PASS** (`2m 38s`, `/tmp/p69_98f06fb_check.log`) |
| `oc-core --lib job` | `98f06fb` | **10/10 PASS** (`4.66s`, `/tmp/p69_job_test.log`) |

## Known Remaining Differences (Explicit)

- `GET /api/info` and `--version` still emit `opencode 2.6.3` in Rust workspace metadata (`Cargo.toml`).
- `POST /api/session` cold first-create latency is higher on Rust (`237–255 ms`) than upstream (`14–21 ms`); see `V267_PERFORMANCE_REPORT.md`.
- Retired env-secret runtime paths are removed from Rust; the compatibility table remains and a clear-on-upgrade migration is implemented. Full differential reruns are pending.
- `#71459` delayed `--continue` overlay and `#73679` desktop GUI bundles (`plugin.gui` `include=files`/`revision`) are documented as not yet ported / not applicable.


## Phase 70 Re-Certification Addendum (`6476571` / `09512f6`)

- Rebuilt `opencode-rs` (`v2.6.7`, `LTO=off`, `codegen-units=16`, `strip=true`, `297,543,408 B`, SHA-256 `cf635ac2b4a9fc252527fb6229ec78e88472839171b0e42d0eb3818ff9717b8f`).
- Harness: `/tmp/p70_cert_bench.py` → `/tmp/p70_cert_bench.json` (3× consecutive runs).
- `GET /api/info` now emits `"version":"2.6.7"` (`156 B` vs upstream detached `178 B`, identical keys/types/caps).
- The removed-secret router regression now verifies route absence in OpenAPI/generated operations and pre-validation rejection. The full differential suite has not yet been rerun against the changed binary.
- `release::version::tests::v267_compat_and_app_version_aligned`: **1/1 PASS** (`0.02s`).


## Phase 71 Reconciliation (2026-12-23)

- Corpus size: **252 cases**.
- Focused routes probe (7 cases: removed secret GET/PUT valid/PUT invalid/DELETE, removed env-secret GET, job cancel with and without `quiet`) passed against upstream v2.6.7 and the then-current Rust release binary. This predates the latest Plan-agent and feature-flag fixes and is not final certification.
- The first complete corpus attempt ended before a summary after `/tmp` reached the user's 2.8 GiB quota. It exposed real mismatches in agent instructions and feature flags as well as quota-induced failures; those two real mismatches have since been fixed and targeted unit tests pass.
- Final release rebuild and three consecutive full runs have not yet completed. A Fedora Sequoia acceptance workload is active, so parity builds are paused. No complete-run counts or verdict are claimed here.

## Phase 72 Three-Run Result (2026-12-23)

The exact upstream v2.6.7 source and executable were used. Rust was built from the current isolated worktree for the third run (debug executable SHA-256 before the final TUI-only marker correction: `c60716b28aa8f861d261eaf8bc5939a538ce833796f29d33f3050f563fb22777`). Each run loaded all **252/252** cases and ended with **251 PASS, 1 FAIL, 0 skips, exit code 1**. The only failure was `zz-oauth-gitlab-complete`, before any MITM request, because upstream setup waited for port 8080 to become free. The unrelated listener was not stopped or changed. This is a reproducible environmental blocker; it does not satisfy the zero-failure acceptance rule.

The final TUI marker-only change was validated separately by the select marker regression and normalized live PTY capture; the 252-case corpus was not rerun with the post-marker binary.

## Phase 76 Differential Follow-up

After LiteLLM, TUI theme, Code Mode shell-output and read-limit changes, three consecutive complete corpus attempts each loaded **252/252** cases and produced **251 PASS, 1 FAIL, 0 skips, exit code 1**. The only failure was `zz-oauth-gitlab-complete`: upstream setup could not acquire callback port 8080 (`mitmHits=0`). The unrelated listener was preserved. The first attempt's Rust executable SHA-256 was `3d6cb5de52cf6917cebed946c0011c714b99cd81aa70a43f61353f178ecc48bb`; upstream executable SHA-256 remained `5766e4d8450e53778d3c6225d51e34a19c88177136378c005c2533be6fcc071a`.

The exact upstream Code Mode shell test could not start because `packages/core/node_modules/effect` resolves to a missing root `.bun` package; this was left untouched and no Bun registry access was made. Rust's full `oc-tools` suite passed **340/340**, including a real 70 KiB Code Mode shell fixture. The full `oc-core` library suite passed **472/472** when test temporary databases were redirected from the constrained `/tmp` to `/home`; the initial default-temp run had 56 shared SQLite disk-I/O failures. The integrated `opencode-rs` debug build and differential harness self-test passed. Acceptance remains blocked by the port-8080 OAuth setup and other unverified parity requirements.
