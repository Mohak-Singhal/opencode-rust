# OpenCode v2.6.7 Final Acceptance (Phase 69J)

- **Date**: 2026-12-22
- **Target**: `anomalyco/opencode v2.6.7` (`e78283a2217c8c7501c5b45a4687ab1781f8e8c2`)
- **Frozen `v2.6.3` baseline**: `b07929d267e96edc8aa85fa8fd6e753fe349a26a` (local annotated tag `v2.6.3-p68-baseline`, preserved untouched)
- **Active branch**: `parity/opencode-v2.6.7-wave1` (`d397094`)
- **Verdict**: **PARTIAL — PARITY GAPS & FEDORA VERIFICATION REMAIN**

## What Is Done & Verified

- **Phase 68 `v2.6.3` TUI certification**: Theme picker **PASS**, Session rename **PASS** against pinned upstream `v2.6.3` (`9733791`, binary SHA-256 `aee7346a54f8290388cf317fc264a5705815ed4994879b223d541aa15b5d9117`).
- **Upstream `v2.6.7` checkout**: `/home/fefora/oc-ref-267` pinned at `e78283a2217c8c7501c5b45a4687ab1781f8e8c2`.
- **Wave 1 P0 verified on Fedora**: `#64886`, `#72662`, `#74368`, `#73106`, `#73539` (59/59 unit PASS), `#71528` (1/1 unit PASS), and `#71864` (`cargo check -p oc-backend` PASS).
- **Wave 2 D/E/F verified on Fedora**: `#72725` ETag/304 (4/4 PASS), `#72717` SSE gzip (3/3 PASS), `#72486` immediate first delta (`oc-core` compiled cleanly), `#72418` read-tool media (37/37 PASS), `#72433` non-interactive shell env (72/72 PASS), `#73058`/`#73079` Gemini Helium defaults (4/4 PASS), and `#72762` Copilot image models (9/9 PASS).
- **Verified already present**: `#72432` (stub-model guard), `#72721`/`#72755` (watcher cleanup), `#72716` (hyper persistent HTTP/1.1 keep-alive avoids Bun/Node's 5 s default), and `#73209` (stateless Code Mode `llm()` in `oc-core/src/codemode/agents.rs` + `oc-core/src/host/subagent.rs`).

## Verified Since Wave 1

- `d397094`: `#65524`/`#72657` `tool_output.rs` middle-truncation (10/10 `tool_output` unit PASS on Fedora, `0.01s`) and `permission.list` live-location guard (`cargo check -p oc-backend` PASS on Fedora, `2m 43s`).

## Remaining Gaps Before 100% `v2.6.7` Acceptance

1. **Fedora sync, compile, test & 3× differential certification** (currently blocked because SSH MCP tools disconnected after session reconnect).
2. **Remaining upstream `v2.6.7` ports**: `#65524`/`#72657` middle-truncation markers, `#72762` Copilot image models, `#72716` explicit 60s/65s hyper keep-alive timeouts (if desired beyond hyper defaults), `#72908`/`#72910` idle init/empty writes, `#73209` stateless Code Mode `llm()`, `#71471`/`#71459` progressive TUI timeline, `#71897` cache telemetry, `#72688`/`#70566`/`#72241` provider/transcription/quota updates, `env-secret` removal, and `job.cancel` `quiet` / `permission.list` live-session guard.
3. **Performance benchmarks** (median + p95) on Fedora.

## Boundaries Preserved

- `/home/fefora/oc-port`, Mac `D crates/oc-plugin/host/dist/host.js`, `v2.6.3-p68-baseline`, and unrelated Fedora services/builds were left untouched.
- No pushes, merges, releases, tag pushes, Windows tests, or paid/Superlinked API calls were performed.
