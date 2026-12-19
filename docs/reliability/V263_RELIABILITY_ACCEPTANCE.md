# OpenCode Rust v2.6.3 — Reliability Acceptance

- **Commit**: `1c108ccc3ab4f7017a4238220959dc802f8220fd`
- **Date**: `2026-12-19`

## Acceptance criteria status

| Criterion | Status | Evidence |
| --- | --- | --- |
| 100/100 lifecycle cycles pass | **PASS** | `lifecycle-result.txt`: PASS=100 FAIL=0, 656s |
| No unrecovered session corruption | **PASS** (Mac) | `session list` after 100 cycles + provider-error runs |
| No persistent orphaned workers | **PASS** (Mac) | `ps` checks; no stray serve processes from test runs |
| No critical crashes | **PASS** | No panics in lifecycle/provider-error runs |
| No unexplained unbounded memory growth | **PASS** (early) | Soak RSS stabilized 18–24 MB; ongoing |
| Both 24-hour idle soaks complete | **IN PROGRESS** | Mac soak PID 57394 (serve), monitor 57416; Fedora not started |
| Recovery tests pass on Mac and Fedora | **PARTIAL** | Mac: restart_kill, shell_shutdown, oc-storage pass; Fedora pending |
| All confirmed defects have regression coverage | **N/A** | No new defects confirmed in this pass |
| Changes committed locally | **PENDING** | Docs to be committed |

## In-progress work

- Mac idle soak: server PID `57394`, monitor PID `57416`, sampling `/tmp/rel-work/soak-rss.csv` (1440 samples / 24 h).
- Fedora soak and lifecycle: not yet started.

## Commands (exact)

```
# Mac lifecycle
/tmp/rel-work/lifecycle.sh  # PID 57376, completed

# Mac soak
/tmp/rel-work/soak-start.sh   # serve PID 57394
/tmp/rel-work/soak-monitor.sh # monitor PID 57416

# Tests
cargo fmt --check
cargo test --package oc-storage
cargo test --package opencode-rs --test restart_kill
cargo test --package opencode-rs --test shell_shutdown
```

## Limitations

- 24-hour soaks not complete; do not claim completion.
- Fedora platform pass pending.
- Clippy full workspace not run.
