# OpenCode v2.6.7 Complete Parity Matrix (Phase 69)

- **Target upstream**: `anomalyco/opencode` tag `v2.6.7` (`e78283a2217c8c7501c5b45a4687ab1781f8e8c2`)
- **Certified baseline**: `v2.6.3` (`af61279cc079a90a911258eea4d20790a4ad2ac7`), Rust tag `v2.6.3-p68-baseline` (`b07929d267e96edc8aa85fa8fd6e753fe349a26a`)
- **Rust branch**: `parity/opencode-v2.6.7-wave1` (`b2c424c`)
- **Status date**: 2026-12-22

> Status definitions: `IMPLEMENTED & VERIFIED` (built/tested on Fedora), `IMPLEMENTED (PENDING FEDORA)` (committed locally on `parity/opencode-v2.6.7-wave1`, awaiting Fedora compile/test sync because SSH MCP tools disconnected), `VERIFIED ALREADY PRESENT`, `MISSING`, `PARTIAL`, `NOT APPLICABLE`.

## Wave 1 — Security & Correctness (Phase 69C)

| Issue / Area | Summary | Rust Status | Evidence / Commit |
|---|---|---|---|
| `#64886` | Entra multi-tenant MCP OAuth issuer `{tenantid}` validation | IMPLEMENTED & VERIFIED | `9733791` (59/59 unit PASS on Fedora) |
| `#72662` | MCP same-origin OAuth headers / no cross-origin leakage | IMPLEMENTED & VERIFIED | `9733791` (59/59 unit PASS on Fedora) |
| `#74368` | Phase 68 / Wave 1 security/correctness fix | IMPLEMENTED & VERIFIED | `9733791` (59/59 unit PASS on Fedora) |
| `#73106` | Bare Claude tool-name compatibility | IMPLEMENTED & VERIFIED | `9733791` (59/59 unit PASS on Fedora) |
| `#73539` | Continue after empty stop responses | IMPLEMENTED & VERIFIED | `9733791` (59/59 unit PASS on Fedora) |
| `#72432` | Prevent unintended stub-model recreation | VERIFIED ALREADY PRESENT | `ClaudeContextCaps::models` / `OpenAiContextCaps::models` iterate only `editor.list(None)` and gate on `editor.get(&pid, &mid)` |
| `#71528` | Quietly cancel persistent shells when `run` exits | IMPLEMENTED & VERIFIED | `5fe3de0` (`persistent_shell_ids_filters_running_shells_since_prompt` PASSED on Fedora, `0.00s`) |
| `#71864` | Recheck held child subagents on inbox cancel | IMPLEMENTED (PENDING FEDORA) | `5fe3de0` (`oc-backend` check started on Fedora PID `41888`, `/tmp/p69_5fe3de0_test.log`) |
| `#72721` / `#72755` | File-watcher cleanup on close/drop | VERIFIED ALREADY PRESENT | `close_location` removes/aborts watcher task; `ConfigWatch` owns `notify::RecommendedWatcher` |

## HTTP, SSE & Performance (Phase 69D)

| Issue / Area | Summary | Rust Status | Evidence / Commit |
|---|---|---|---|
| `#72725` | Weak `ETag` & RFC 9110 `If-None-Match` → `304` middleware + CORS `etag, vary` | IMPLEMENTED (PENDING FEDORA) | `d2b2127` (`crates/oc-server/src/etag.rs`, `cors.rs`, `server.rs`, `lib.rs`) |
| `#72717` | Per-frame `Z_SYNC_FLUSH` gzip level 6 for `GET /api/event` | IMPLEMENTED (PENDING FEDORA) | `b2c424c` (`crates/oc-server/src/sse_gzip.rs`, `Cargo.toml`, `lib.rs`, `server.rs` inside `mark_vary` & `CompressionLayer`) |
| `#72486` | Immediate first streaming delta before trailing batch | IMPLEMENTED (PENDING FEDORA) | `5d18fe5` (`crates/oc-core/src/publisher/fragments.rs`) |
| `#72716` | HTTP `keepAliveTimeout` 60s / `headersTimeout` 65s | PARTIAL | `axum::serve` uses `hyper` HTTP/1.1 keep-alive defaults (no 5s Node/Bun timeout). Exact 60s/65s timeouts require `hyper_util::server::conn::auto::Builder` |
| `#72908` / `#72910` | Avoid unnecessary idle init and empty writes | MISSING | Not yet audited/ported on `oc-backend`/`oc-core` |
| `#73209` | Stateless Code Mode `llm()` behavior | MISSING | Not yet audited/ported |

## Tools, TUI & UX (Phase 69E)

| Issue / Area | Summary | Rust Status | Evidence / Commit |
|---|---|---|---|
| `#72433` | 14 non-interactive shell `NON_INTERACTIVE_ENV` defaults | IMPLEMENTED (PENDING FEDORA) | `5d18fe5` (`crates/oc-tools/src/tools/shell/run.rs`) |
| `#72418` | Read-tool media path & `[mime]` output formatting | IMPLEMENTED (PENDING FEDORA) | `5d18fe5` (`crates/oc-tools/src/tools/read.rs` + 4 test assertions) |
| `#65524` / `#72657` | Middle-truncation markers for tool output | MISSING | `oc-tools/src/shell/result.rs` currently uses tail-only capture notices |
| `#71471` / `#71459` | Progressive TUI timeline loading | MISSING | Not yet ported/verified |
| `#71897` | Cache telemetry | MISSING | Not yet ported/verified |
| Session rename & Theme picker | Interactive PTY certification vs `v2.6.3` | IMPLEMENTED & VERIFIED | `V263_PHASE_68_FINAL_TUI_CERTIFICATION.md` (`9733791`, SHA-256 `aee7346a...d9117`) |

## Providers, Multimodal & Server APIs (Phase 69F)

| Issue / Area | Summary | Rust Status | Evidence / Commit |
|---|---|---|---|
| `#73058` / `#73079` | Add `gemini-helium` first & default for Google AI Ultra plan | IMPLEMENTED (PENDING FEDORA) | `72a2121` (`crates/oc-ai/src/catalog/google_ai_plan.rs`) |
| `#72762` | Copilot `capabilities.type`, `UsableImageModel`, `isChat()` | MISSING | `crates/oc-ai/src/catalog/copilot/decode.rs` does not decode `capabilities.type` yet |
| `#73679` | `plugin.gui` `include=files` and `revision` query handling | NOT APPLICABLE (current stub) | `crates/oc-backend/src/backend/plugin.rs` returns `plugin_not_found` (desktop-only `./gui-experimental` bundles) |
| `#72688` | Extended transcription | MISSING | Not yet audited/ported |
| `#70566` | Model catalog updates | MISSING | Not yet audited/ported |
| `#72241` | Quota handling updates | MISSING | Not yet audited/ported |
| `env-secret` removal | Upstream removed `handlers/env-secret.ts`, `tool/plugin/env-secret.ts`, `tool/plugin/wait.ts` | MISSING | Not yet removed/deprecated in Rust |
| `job.cancel` `quiet` param / `permission.list` live guard | Server handler diffs in `packages/server/src` | MISSING | Not yet verified in Rust handlers |

## Summary Counts (Audited Items)

- **IMPLEMENTED & VERIFIED (Fedora)**: 6 (`#64886`, `#72662`, `#74368`, `#73106`, `#73539`, `#71528`) + Phase 68 TUI certification
- **VERIFIED ALREADY PRESENT**: 2 (`#72432`, `#72721`/`#72755`)
- **IMPLEMENTED (PENDING FEDORA)**: 6 (`#71864`, `#72725`, `#72717`, `#72486`, `#72433`, `#72418`, `#73058`/`#73079`) — 7 issues across 5 commits (`5fe3de0`..`b2c424c`)
- **PARTIAL**: 1 (`#72716`)
- **NOT APPLICABLE**: 1 (`#73679` GUI bundles)
- **MISSING / NOT YET AUDITED**: 12+ (`#72908`/`#72910`, `#73209`, `#65524`/`#72657`, `#71471`/`#71459`, `#71897`, `#72762`, `#72688`, `#70566`, `#72241`, `env-secret` removal, `job.cancel`/`permission.list` guards, Bun Code Mode diff)
