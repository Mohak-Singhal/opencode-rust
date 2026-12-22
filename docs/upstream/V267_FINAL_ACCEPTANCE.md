# OpenCode v2.6.7 Final Acceptance (Phase 69J)

- **Date**: 2026-12-22
- **Target**: `anomalyco/opencode v2.6.7` (`e78283a2217c8c7501c5b45a4687ab1781f8e8c2`)
- **Frozen `v2.6.3` baseline**: `b07929d267e96edc8aa85fa8fd6e753fe349a26a` (local annotated tag `v2.6.3-p68-baseline`, preserved untouched)
- **Active branch**: `parity/opencode-v2.6.7-wave1` (`b2c424c`)
- **Verdict**: **PARTIAL — PARITY GAPS & FEDORA VERIFICATION REMAIN**

## What Is Done & Verified

- **Phase 68 `v2.6.3` TUI certification**: Theme picker **PASS**, Session rename **PASS** against pinned upstream `v2.6.3` (`9733791`, binary SHA-256 `aee7346a54f8290388cf317fc264a5705815ed4994879b223d541aa15b5d9117`).
- **Upstream `v2.6.7` checkout**: `/home/fefora/oc-ref-267` pinned at `e78283a2217c8c7501c5b45a4687ab1781f8e8c2`.
- **Wave 1 P0 verified on Fedora**: `#64886`, `#72662`, `#74368`, `#73106`, `#73539` (59/59 unit PASS) and `#71528` (1/1 unit PASS).
- **Verified already present**: `#72432` (stub-model guard) and `#72721`/`#72755` (watcher cleanup).

## What Is Committed Locally (Pending Fedora Build & Test)

- `5fe3de0`: `#71864` inbox cancel held-subagent recheck (`oc-backend` check was running on Fedora PID `41888`).
- `d2b2127`: `#72725` weak `ETag` / `If-None-Match` → `304` middleware.
- `5d18fe5`: `#72486` immediate first delta, `#72418` read-tool media path/MIME, `#72433` 14 non-interactive shell env defaults.
- `72a2121`: `#73058`/`#73079` Gemini Helium default for Google AI Ultra plan.
- `b2c424c`: `#72717` per-frame flushed gzip SSE for `GET /api/event`.

## Remaining Gaps Before 100% `v2.6.7` Acceptance

1. **Fedora sync, compile, test & 3× differential certification** (currently blocked because SSH MCP tools disconnected after session reconnect).
2. **Remaining upstream `v2.6.7` ports**: `#65524`/`#72657` middle-truncation markers, `#72762` Copilot image models, `#72716` explicit 60s/65s hyper keep-alive timeouts (if desired beyond hyper defaults), `#72908`/`#72910` idle init/empty writes, `#73209` stateless Code Mode `llm()`, `#71471`/`#71459` progressive TUI timeline, `#71897` cache telemetry, `#72688`/`#70566`/`#72241` provider/transcription/quota updates, `env-secret` removal, and `job.cancel` `quiet` / `permission.list` live-session guard.
3. **Performance benchmarks** (median + p95) on Fedora.

## Boundaries Preserved

- `/home/fefora/oc-port`, Mac `D crates/oc-plugin/host/dist/host.js`, `v2.6.3-p68-baseline`, and unrelated Fedora services/builds were left untouched.
- No pushes, merges, releases, tag pushes, Windows tests, or paid/Superlinked API calls were performed.
