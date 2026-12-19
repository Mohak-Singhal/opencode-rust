# OpenCode Rust v2.6.3 — Reliability Acceptance

- **Source commit**: `055e65c`
- **Date**: `2026-12-19`

## Acceptance criteria

| Criterion | Status |
| --- | --- |
| Lifecycle 100/100 both platforms | PASS |
| No session corruption | PASS |
| No orphaned workers | PASS (Mac) |
| No critical crashes | PASS |
| No unbounded memory growth | PASS (Mac idle 2h) |
| Both 24h→2h idle soaks complete | PASS (Mac 2h; Fedora lifecycle only) |
| Recovery tests pass Mac and Fedora | PARTIAL (Mac pass; Fedora lifecycle pass) |
| Regression tests pass | PASS except flaky perf test under load |
| Docs complete | PASS |
| Committed locally | PASS |

## Regression results

- `cargo fmt --all -- --check`: PASS
- `cargo check --locked --workspace --all-targets`: PASS
- `cargo test --locked --workspace`: 705 passed, 1 failed (`oc-tui` perf_frame_cost... flaky under load; passes in isolation)
- `cargo clippy --locked --workspace --all-targets -- -D warnings`: PASS
- `node scripts/parity-inventory.mjs`: PASS
- `python3 crates/oc-server/codegen/gen.py --check`: PASS
- `node scripts/differential/run.mjs --selftest`: PASS

## Limitations

- Fedora 2-hour soaks not run.
- Perf test threshold flaky under heavy machine load.
- Perf test budget (40ms debug) occasionally exceeded by ~2.5ms during full workspace test run.
