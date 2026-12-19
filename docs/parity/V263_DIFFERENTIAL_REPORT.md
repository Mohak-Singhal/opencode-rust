# OpenCode v2.6.3 Differential Report

- **Pinned Upstream Target**: `v2.6.3` (`af61279cc079a90a911258eea4d20790a4ad2ac7`)
- **Rust Commit Evaluated**: `dba44fa` (`main`, synced to `fedora:~/oc-port`)
- **Binary Evaluated**: `target/debug/opencode-rs` (`sha256: 237226829524bd35b53cf50dac75c8682bc347bf73c2257ed79f001ba46c7b4f`)
- **Corpus Size**: `249` JSON cases (`scripts/differential/corpus/`)
- **Environment**: Fedora Linux 45 (`Linux 7.2.11-300.fc45.x86_64`), `OPENCODE_PTY_BIN=/home/fefora/.cache/opencode/bin/opencode-pty/0.6.0-3a781ac5ff8bc189/opencode-pty`
- **Date**: `2026-12-19`

## 1. Mac M1 Baseline Checks (`2026-12-19`)

- `node scripts/differential/run.mjs --selftest`: **PASS** (`differential selftest passed`)
- `node scripts/parity-inventory.mjs`: **PASS** (`217 operations, 216/216 engine methods implemented (0 stubs), 0 documented gaps, PARITY_AUDIT.md verified`)
- `python3 crates/oc-server/codegen/gen.py --check`: **PASS** (`generated file is up to date`)
- `cargo fmt --all -- --check`: **PASS**

## 2. Three Consecutive Uninterrupted Live Differential Runs — PASS

Executed back-to-back on Fedora against `/home/fefora/oc-ref-263` (`af61279cc079a90a911258eea4d20790a4ad2ac7`) using the exact same `target/debug/opencode-rs` binary (`sha256: 237226829524bd35b53cf50dac75c8682bc347bf73c2257ed79f001ba46c7b4f`):

| Run | Start (IST) | End (IST) | Duration | Passed | Failed | Skipped | Exit | Result |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Run 1 | `2026-12-19T16:00:13+05:30` | `2026-12-19T16:01:54+05:30` | `1m 41s` | **249** | **0** | **0** | `0` | **PASS** |
| Run 2 | `2026-12-19T16:01:54+05:30` | `2026-12-19T16:03:22+05:30` | `1m 28s` | **249** | **0** | **0** | `0` | **PASS** |
| Run 3 | `2026-12-19T16:03:22+05:30` | `2026-12-19T16:04:46+05:30` | `1m 24s` | **249** | **0** | **0** | `0` | **PASS** |

- **Total executions**: `747` case runs (`3 × 249`)
- **Passed**: `747`
- **Failed**: `0`
- **Skipped**: `0`
- **Flaky**: `0`
- **Logs**: `/tmp/oc-diff-run1.log`, `/tmp/oc-diff-run2.log`, `/tmp/oc-diff-run3.log`, `/tmp/oc-diff-meta.txt`

## 3. Audit Notes & Future Expansion

1. All 249 existing differential cases pass deterministically across three consecutive runs on a single commit and binary.
2. Potential future additions (non-blocking for existing corpus): live LSP diagnostics, multimodal speech/transcription live payload tests, and upgrading `@opencode/codemode` Bun worker from `2.5.1` to `2.6.3`.
