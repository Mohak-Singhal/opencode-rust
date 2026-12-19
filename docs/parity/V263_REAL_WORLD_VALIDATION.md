# OpenCode v2.6.3 Real-World Replacement Validation

- **Pinned Upstream Target**: `v2.6.3` (`af61279cc079a90a911258eea4d20790a4ad2ac7`)
- **Rust Commit Evaluated**: `6e224f05f682950e02e308c2873ca86cf5f7fab7` (`main`)
- **Application Release Target**: `2.6.3-rs.1`
- **Date**: `2026-12-19`

## Environment Status

| Platform | Status | Notes |
| --- | --- | --- |
| macOS (Apple Silicon M1) | PARTIAL | Baseline checks (`parity-inventory`, `codegen --check`, `differential --selftest`, `cargo fmt --check`) passed on `2026-12-19`. Prior `release::security_tests` passed 6/6 on `/Volumes/WD-SN770` cache (`UPDATE_SYSTEM_ACCEPTANCE.md`). |
| Fedora Linux (Ryzen 5 4500U) | BLOCKED | `https://fedora.tailb05b19.ts.net` returned `502 Bad Gateway` (`CONNECTION_CLOSED`) on `2026-12-19`. Prior verification (`2026-12-18/19`) passed `fmt`, `check`, `clippy`, `audit`, and 2478 composite tests. |

## Representative Coding Workflows (A–H)

| Workflow | Description | macOS | Fedora | Evidence / Blocker |
| --- | --- | --- | --- | --- |
| A | New Rust project (init, generate, compile, fix test) | NOT TESTED | BLOCKED | Requires live agent session run against isolated temp project |
| B | Existing repository (inspect, multi-file edit, tests, preserve git) | NOT TESTED | BLOCKED | Requires live agent session run |
| C | Shell and tools (nonzero exit, cancel long command, recover) | PARTIAL | BLOCKED | Unit/integration suites (`shell_shutdown` 3/3, `oc-tools` 348/348) passed prior on Fedora |
| D | Sessions (create, persist, restart, resume) | PARTIAL | BLOCKED | `session_move_import_parity` (3/3), `session_subpath` (1/1) passed prior on Fedora |
| E | MCP (connect, discover, execute, malformed, reconnect) | PARTIAL | BLOCKED | `oc-mcp --lib` 59/59 passed prior on Fedora; PR #72293 ported |
| F | Providers (discover, select, switch, errors, config persist) | PARTIAL | BLOCKED | `oc-ai --lib` 184/184 passed prior on Fedora (incl. Bifrost/Kong/Portkey) |
| G | TUI (launch, menus, shortcuts, resize, commands) | NOT TESTED | BLOCKED | `oc-tui --lib` 706/706 passed prior on Fedora; live terminal automation not run |
| H | Failure recovery (interrupt, network fail, restart, no corruption) | PARTIAL | BLOCKED | `restart_kill` (1/1), `release::security_tests` transactional rollback (6/6) passed |

## Next Steps When Fedora Is Online

1. Restore connectivity to `fedora.tailb05b19.ts.net` (`/home/fefora/oc-port`).
2. Run isolated `HOME`/`XDG_DATA_HOME`/`XDG_CONFIG_HOME` end-to-end tests for Workflows A–H against both `/home/fefora/oc-ref-263` and `target/debug/opencode-rs`.
3. Capture live TUI startup, navigation, prompt submission, cancellation, and exit evidence with explicit terminal dimensions.
