# OpenCode Rust v2.6.3 — Failure Recovery

- **Commit**: `1c108ccc3ab4f7017a4238220959dc802f8220fd`
- **Date**: `2026-12-19`

## Scenarios tested

| Scenario | Method | Result |
| --- | --- | --- |
| Worker / subagent crash mid-execution | `cargo test --package opencode-rs --test restart_kill` (`kill_mid_subagent_restarts_and_reports_exactly_once`) | **PASS** |
| SIGTERM stops nested shell command | `cargo test --package opencode-rs --test shell_shutdown` (`sigterm_stops_a_nested_shell_command`) | **PASS** |
| Managed service SIGTERM stops shell command | same suite (`managed_service_sigterm_stops_a_shell_command`) | **PASS** |
| stdio EOF stops shell command | same suite (`stdio_eof_stops_a_shell_command`) | **PASS** |
| Database WAL recovery (corrupt main header) | `cargo test --package oc-storage` (`wal_recovers_when_main_header_corrupt`) | **PASS** |
| DB-only copy drops uncheckpointed WAL rows | `cargo test --package oc-storage` (`db_only_copy_drops_uncheckpointed_wal_rows`) | **PASS** |
| Migration upgrade from v70 state | `cargo test --package oc-storage` (`migration_upgrade_from_70_state_backfills_artifacts_and_applies_codemode_repl`) | **PASS** |
| 100 startup/shutdown + session cycles | isolated lifecycle script | **PASS** (100/100) |

## Network / provider failure injection

- Default provider free-tier limit reached during `run` produced a clean error (`Free usage limit reached...`) without crash; session row still persisted and listed. No corruption.
- Invalid provider responses: not directly exercised in this pass; covered by `oc-ai` unit tests (not rerun here).

## MCP connect/disconnect

- Not executed end-to-end in this pass. `oc-mcp` has unit tests (`manager`, `pool`, `transport/http`, `protocol`). Recommended rerun: `cargo test --package oc-mcp`.

## PTY cancellation

- Covered indirectly via `shell_shutdown` (SIGTERM/EOF). `oc-persistent-pty` unit tests not rerun here.

## Interrupted file operations

- Not separately exercised; storage WAL recovery tests cover crash-consistency of DB. File-level atomicity relies on existing tool implementation; no new evidence collected.

## Graceful and forced shutdown

- `serve` started cleanly and responded on configured port; `SIGTERM` path exercised by `shell_shutdown` managed-service test.

## Session and file integrity after scenarios

- `session list` succeeded after all 100 lifecycle cycles and after provider-error runs.
- DB recovery tests pass.

## Limitations

- Network disconnect/reconnect, HTTP timeouts, MCP server termination, PTY cancellation, interrupted file ops, and database restart were not all exercised live on both platforms; reliance on existing unit tests plus partial live evidence.
- Fedora recovery pass pending.
