# OpenCode v2.6.7 Differential Certification (Phase 69H)

- **Upstream `v2.6.7` reference checkout**: `/home/fefora/oc-ref-267` (`e78283a2217c8c7501c5b45a4687ab1781f8e8c2`, shallow `--depth 1 --branch v2.6.7`, **not yet built**)
- **Upstream `v2.6.3` baseline checkout**: `/home/fefora/oc-ref-263` (`af61279cc079a90a911258eea4d20790a4ad2ac7`, SHA-256 `aeb3429a516a9a7a8d612af5ec17cfdc60c5126c8afbac23e7fac2c7c10b72b9`)
- **Rust branch**: `parity/opencode-v2.6.7-wave1` (`b2c424c`)
- **Verdict**: **BLOCKED / NOT YET EXECUTED** (3× consecutive differential runs against exact `v2.6.7` binary have not been run because Fedora SSH MCP tools disconnected during session reconnect).

## Prior Verified Runs (Still Valid for Baseline / Wave 1)

| Suite | Commit | Environment | Result |
|---|---|---|---|
| Phase 68 TUI (Theme picker + Session rename) | `9733791` | Fedora `/home/fefora/oc-p68-w1` vs `/home/fefora/oc-ref-263` | **PASS** (`V263_PHASE_68_FINAL_TUI_CERTIFICATION.md`) |
| Wave 1 P0 unit tests (`#64886`, `#72662`, `#74368`, `#73106`, `#73539`) | `9733791` | Fedora `/home/fefora/oc-p68-w1` | **59/59 PASS** |
| `#71528` `persistent_shell_ids_filters_running_shells_since_prompt` | `5fe3de0` | Fedora `/home/fefora/oc-p68-w1` | **1/1 PASS** (`0.00s`) |
| `#71864` `cargo check -p oc-backend` | `5fe3de0` | Fedora `/home/fefora/oc-p68-w1` (`/tmp/p69_5fe3de0_test.log`) | **PASS** (`Finished dev profile in 5m 24s`) |

## Pending Verification on Fedora (`d2b2127..b2c424c`)

- Build exact upstream `v2.6.7` binary in `/home/fefora/oc-ref-267` and record SHA-256.
- Sync commits `d2b2127`, `5d18fe5`, `72a2121`, `b2c424c` to `/home/fefora/oc-p68-w1`.
- Run targeted Rust unit/integration tests with `CARGO_BUILD_JOBS=1 CARGO_INCREMENTAL=0`:
  - `cargo test -p oc-server etag sse_gzip`
  - `cargo test -p oc-core fragments`
  - `cargo test -p oc-tools read shell`
  - `cargo test -p oc-ai google_ai_plan`
- Run 3× consecutive differential runs against exact `v2.6.7` HTTP/SSE/tool fixtures (including ETag/304, per-frame gzip SSE, immediate first delta, non-interactive shell env, media path/MIME).
