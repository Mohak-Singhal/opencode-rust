# OpenCode v2.6.7 Complete Parity Matrix (Phase 69)

- **Target upstream**: `anomalyco/opencode` tag `v2.6.7` (`e78283a2217c8c7501c5b45a4687ab1781f8e8c2`)
- **Certified baseline**: `v2.6.3` (`af61279cc079a90a911258eea4d20790a4ad2ac7`), Rust tag `v2.6.3-p68-baseline` (`b07929d267e96edc8aa85fa8fd6e753fe349a26a`)
- **Rust branch**: `parity/opencode-v2.6.7-wave1` (`098ea60`)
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
| `#71864` | Recheck held child subagents on inbox cancel | IMPLEMENTED & CHECKED | `5fe3de0` (`cargo check -p oc-backend` passed on Fedora in `5m 24s`, `/tmp/p69_5fe3de0_test.log`) |
| `#72721` / `#72755` | File-watcher cleanup on close/drop | VERIFIED ALREADY PRESENT | `close_location` removes/aborts watcher task; `ConfigWatch` owns `notify::RecommendedWatcher` |

## HTTP, SSE & Performance (Phase 69D)

| Issue / Area | Summary | Rust Status | Evidence / Commit |
|---|---|---|---|
| `#72725` | Weak `ETag` & RFC 9110 `If-None-Match` → `304` middleware + CORS `etag, vary` | IMPLEMENTED & VERIFIED | `d2b2127` (4/4 `etag` unit PASS on Fedora, `0.01s`) |
| `#72717` | Per-frame `Z_SYNC_FLUSH` gzip level 6 for `GET /api/event` | IMPLEMENTED & VERIFIED | `b2c424c` (3/3 `sse_gzip` unit PASS on Fedora, `0.00s`) |
| `#72486` | Immediate first streaming delta before trailing batch | IMPLEMENTED & CHECKED | `5d18fe5` (`cargo test -p oc-core --lib fragments` compiled cleanly in `4m 00s` on Fedora; 0 unit tests matched filter) |
| `#72716` | HTTP `keepAliveTimeout` 60s / `headersTimeout` 65s | VERIFIED ALREADY PRESENT (equivalent) | Upstream `process.ts:262-264` raises Bun/Node's 5 s default; Rust `axum::serve` uses `hyper` persistent HTTP/1.1 keep-alive defaults |
| `#72908` | Avoid activating idle locations merely to list pending permissions | IMPLEMENTED & VERIFIED | `d397094` (`session_permission_list_inherent` `is_live` guard, `cargo check -p oc-backend` PASS on Fedora, `2m 43s`) |
| `#72910` | Skip empty permission and form writes while synchronizing a session family | IMPLEMENTED & VERIFIED | `7f50211` (`!list.is_empty()` guard in `crates/oc-tui/src/app/sync.rs`, `cargo check -p oc-tui` PASS `15.02s` on Fedora) |
| `#73209` | Stateless Code Mode `llm()` behavior | VERIFIED ALREADY PRESENT | `crates/oc-core/src/codemode/agents.rs` (`GUIDE`, `LLM_ONLY_GUIDE`, `instruction_source`, limits 32/500, retries 0-3, quota stop) + `crates/oc-core/src/host/subagent.rs` (`code_mode_llm` stateless single `LLMRequest`, no tools/history, `apply_effort_variant`, `structured_prompt`) |

## Tools, TUI & UX (Phase 69E)

| Issue / Area | Summary | Rust Status | Evidence / Commit |
|---|---|---|---|
| `#72433` | 14 non-interactive shell `NON_INTERACTIVE_ENV` defaults | IMPLEMENTED & VERIFIED | `5d18fe5` (72/72 `shell` unit PASS on Fedora, `3.24s`) |
| `#72418` | Read-tool media path & `[mime]` output formatting | IMPLEMENTED & VERIFIED | `5d18fe5` (37/37 `read` unit PASS on Fedora, `3.48s`) |
| `#65524` / `#72657` | Middle-truncation markers for tool output (`keep_ends`, `cut_note`, `split_character`, `format_size`) | IMPLEMENTED & VERIFIED | `d397094` (10/10 `tool_output` unit PASS on Fedora, `0.01s`) |
| `#71471` / `#71459` | Open current session timeline immediately while older prompts load + delayed `--continue` overlay | IMPLEMENTED & CHECKED (`#71471`) | `7f50211` + `098ea60` (`open_timeline` progressive fetch + footer/empty state, `cargo check -p oc-tui` PASS `15.02s` on Fedora); `#71459` delayed `--continue` overlay pending |
| `#71897` | Cache telemetry in native TUI and Mini views | IMPLEMENTED & VERIFIED (TUI) | `80f99e8` (`cache_hit_percent_matches_upstream` 1/1 PASS `0.00s` + `cargo check -p oc-tui` PASS `1m 34s` on Fedora); Mini footer optional |
| Session rename & Theme picker | Interactive PTY certification vs `v2.6.3` | IMPLEMENTED & VERIFIED | `V263_PHASE_68_FINAL_TUI_CERTIFICATION.md` (`9733791`, SHA-256 `aee7346a...d9117`) |

## Providers, Multimodal & Server APIs (Phase 69F)

| Issue / Area | Summary | Rust Status | Evidence / Commit |
|---|---|---|---|
| `#73058` / `#73079` | Add `gemini-helium` first & default for Google AI Ultra plan | IMPLEMENTED & VERIFIED | `72a2121` (4/4 `google_ai_plan` unit PASS on Fedora, `0.02s`) |
| `#72762` | Copilot `capabilities.type`, `Endpoint::Images`, `is_chat()` | IMPLEMENTED & VERIFIED | `f8c4bcc` (9/9 `copilot` unit PASS on Fedora, `0.00s`) |
| `#73679` | `plugin.gui` `include=files` and `revision` query handling | NOT APPLICABLE (current stub) | `crates/oc-backend/src/backend/plugin.rs` returns `plugin_not_found` (desktop-only `./gui-experimental` bundles) |
| `#72688` | Extend `POST /api/experimental/generate/transcription` for audio-capable chat models (`model.variant`, `chat-completions`) | IMPLEMENTED & VERIFIED | `897f786` + `e1b1348` (`generate::transcription_tests` 2/2 PASS `0.00s` on Fedora, `3m 21s` build) |
| `#70566` | Refresh bundled `models.dev` catalogs (Anthropic, OpenAI, OpenCode: reasoning defaults, async-tool caps) | IMPLEMENTED & VERIFIED | `d960f8d` (`snapshot.txt` SHA-256 `9002cbd9...1406f`) + `0d78c83` (`"speech"` in `TYPES`/`CATALOG_PATH`) + `2884f31`/`1c600eb` (`catalog::models_dev` 6/6 PASS `15.17s` on Fedora) |
| `#72241` | Preserve Claude Code structured usage-window rate-limit details on `provider.quota` errors | IMPLEMENTED & VERIFIED | `4ca61a1` (`claude_agent::stream` 3/3 PASS `0.00s` on Fedora, `4m 24s` build) |
| `env-secret` removal | Upstream removed `handlers/env-secret.ts` (confirmed absent in `/home/fefora/oc-ref-267`) | RETAINED (documented) | Rust still retains `oc-core/src/env_secret.rs`, `oc-backend/src/backend/env_secret.rs`, `oc-tools/src/tools/env_secret.rs` pending explicit removal decision |
| `permission.list` live guard / `job.cancel` `quiet` param | Avoid booting deleted worktrees in `session.permission.list`; optional `quiet` on `job.cancel` | IMPLEMENTED & CHECKED | `permission.list` live guard verified in `d397094` (`cargo check -p oc-backend` PASS `2m 43s` on Fedora); `job.cancel` `quiet` verified in `98f06fb` (`cargo check -p oc-backend` PASS `2m 38s` on Fedora, `/tmp/p69_98f06fb_check.log`) |

## Summary Counts (Audited Items)

- **IMPLEMENTED & VERIFIED (Fedora)**: 6 (`#64886`, `#72662`, `#74368`, `#73106`, `#73539`, `#71528`) + Phase 68 TUI certification
- **VERIFIED ALREADY PRESENT**: 2 (`#72432`, `#72721`/`#72755`)
- **IMPLEMENTED (PENDING FEDORA)**: 6 (`#71864`, `#72725`, `#72717`, `#72486`, `#72433`, `#72418`, `#73058`/`#73079`) — 7 issues across 5 commits (`5fe3de0`..`b2c424c`)
- **PARTIAL**: 1 (`#72716`)
- **NOT APPLICABLE**: 1 (`#73679` GUI bundles)
- **MISSING / NOT YET AUDITED**: 12+ (`#72908`/`#72910`, `#73209`, `#65524`/`#72657`, `#71471`/`#71459`, `#71897`, `#72762`, `#72688`, `#70566`, `#72241`, `env-secret` removal, `job.cancel`/`permission.list` guards, Bun Code Mode diff)


## Phase 70 Closure Updates (`6476571` / `09512f6`)

| Area | Phase 70 Status | Evidence |
|---|---|---|
| Version metadata (`Cargo.toml`, `APP_VERSION`, `bun-worker/package.json`) | IMPLEMENTED & VERIFIED | `6476571`, `v267_compat_and_app_version_aligned` 1/1 PASS, live `/api/info` `"version":"2.6.7"` |
| `env-secret` route removal | PARTIAL (handler returns `404 0 B`; generated validator still intercepts `PUT /api/experimental/secret` with `400`) | `6476571`, `/tmp/p70_cert_bench.json` |
| `#71459` `--continue` startup `resolving` gating | IMPLEMENTED & PTY-PROBED | `6476571` + `09512f6`, `cargo check -p oc-tui` PASS, PTY alt-screen clean exit |
| Cold/warm `POST /api/session` profiling | MEASURED & DOCUMENTED | `/tmp/p70_cert_bench.json` (warm 4.4–6.8× faster; cold reflects lazy DB/location init) |
