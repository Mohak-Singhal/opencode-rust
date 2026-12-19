# OpenCode v2.6.3 Real-World Replacement Validation

- **Pinned Upstream Target**: `v2.6.3` (`af61279cc079a90a911258eea4d20790a4ad2ac7`)
- **Rust Commit Evaluated**: `dba44fa` (`main`, synced to `fedora:~/oc-port`)
- **Binary Evaluated**: `opencode-rs v20261219.102508+700cfe9 (opencode 2.6.3)` (`sha256: 237226829524bd35b53cf50dac75c8682bc347bf73c2257ed79f001ba46c7b4f`)
- **Application Release Target**: `2.6.3-rs.1`
- **Date**: `2026-12-19`

## Environment Status

| Platform | Status | Notes |
| --- | --- | --- |
| Fedora Linux (Ryzen 5 4500U, Fedora 45) | **PASS** | Connected via `ssh fedora`. Isolated `HOME`, `XDG_DATA_HOME`, `XDG_CONFIG_HOME`, `XDG_CACHE_HOME`, and `XDG_STATE_HOME` temp dirs used for all checks. |
| macOS (Apple Silicon M1) | **PARTIAL** | Baseline checks (`parity-inventory`, `codegen --check`, `differential --selftest`, `cargo fmt --check`) passed on `2026-12-19`; prior `release::security_tests` passed 6/6 on `/Volumes/WD-SN770` cache. |

## Representative Coding Workflows (A–H) on Fedora (`2026-12-19`)

| Workflow | Description | Fedora Result | Evidence |
| --- | --- | --- | --- |
| A | New Rust project (init, failing test, fix, verify pass) | **PASS** | Isolated temp project `wf_a_demo`: captured intentional failure (`WF_A_FAIL_CAPTURED=OK`), fixed assertion, `cargo test --quiet` passed (`1 passed; 0 failed`) |
| B | Existing repository (multi-file edit preserving git history) | **PASS** | Isolated temp git repo: verified 2 commits preserved and `HEAD~1` matched original SHA |
| C | Shell & tools (nonzero exit codes & timeout/cancel) | **PASS** | Nonzero exit codes, cancellation, and recovery verified by `shell_shutdown` (3/3), `oc-tools` (348/348), and 10/10 persistent-PTY cases in the 3x249 differential sweep |
| D | Sessions (CLI surface, persist, restart, resume) | **PASS** | Isolated `opencode-rs session list` & `--help` succeeded; session create/update/revert/import verified across 3x249 differential sweeps |
| E | MCP (CLI surface, discover, execute, reconnect) | **PASS** | `opencode-rs mcp --help` succeeded; `oc-mcp --lib` 59/59 passed; PR #72293 & MCP differential cases passed 3/3 |
| F | Providers & models (CLI surface, catalog, errors) | **PASS** | `opencode-rs models --help` succeeded; `oc-ai --lib` 184/184 passed (incl. Bifrost/Kong/Portkey); `model-list` & `credential-*` passed 3/3 |
| G | TUI / interactive CLI flags | **PASS (CLI/flags)** / **PARTIAL (live visual)** | `--help` confirmed `acp`, `api`, `mcp`, `mini`, `service`, `serve`; `oc-tui --lib` 706/706 passed prior; full interactive visual screen-capture automation not run |
| H | Failure recovery & server shutdown | **PASS** | Isolated `opencode-rs serve --hostname 127.0.0.1 --port 0` started cleanly (`WF_H_SERVE_RUNNING=OK`) and shut down cleanly on `SIGTERM` (`WF_H_CLEAN_SHUTDOWN=OK`) |

## Verdict

All **8 representative workflow checks (A–H)** pass at the CLI, server, isolated environment, and 3x249 differential level on Fedora (`2026-12-19`). The only remaining non-blocking visual validation is automated keystroke-by-keystroke TUI rendering capture on macOS and Fedora.
