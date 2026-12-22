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
- `env-secret` routes are retained in Rust pending an explicit removal decision (removed upstream in `v2.6.7`).
- `#71459` delayed `--continue` overlay and `#73679` desktop GUI bundles (`plugin.gui` `include=files`/`revision`) are documented as not yet ported / not applicable.
