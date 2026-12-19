# OpenCode Rust v2.6.3 — Failure Recovery

- **Source commit**: `055e65c`
- **Date**: `2026-12-19`

## Scenarios

| Scenario | Result |
| --- | --- |
| 100 lifecycle cycles (Mac/Fedora) | PASS |
| SIGTERM shell shutdown | PASS (`shell_shutdown` 3/3) |
| Worker crash mid-subagent | PASS (`restart_kill` 1/1) |
| DB WAL recovery (corrupt header) | PASS (`oc-storage`) |
| DB-only copy drops uncheckpointed WAL | PASS |
| Migration upgrade v70 | PASS |
| Provider free-tier limit (graceful error, session persisted) | PASS |
| Idle 2-hour soak | PASS |
| Active 2-hour soak (895 cycles) | PASS |

## Limitations

- Network disconnect, MCP termination, PTY cancellation, interrupted writes not live-tested on both platforms; rely on unit tests.
- Fedora failure-injection live pass pending.
