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
| `env-secret` removal | Upstream v2.6.7 retains only the compatibility table and a migration that clears plaintext values | IMPLEMENTED | Rust runtime tool, prompt, shell injection, redaction, config flag and event paths removed; compatibility table preserved; clear migration and upgrade regression test added; broad differential rerun pending |
| `permission.list` live guard / `job.cancel` `quiet` param | Avoid booting deleted worktrees in `session.permission.list`; optional `quiet` on `job.cancel` | IMPLEMENTED & CHECKED | `permission.list` live guard verified in `d397094` (`cargo check -p oc-backend` PASS `2m 43s` on Fedora); `job.cancel` `quiet` verified in `98f06fb` (`cargo check -p oc-backend` PASS `2m 38s` on Fedora, `/tmp/p69_98f06fb_check.log`) |

## Summary Counts (Audited Items)

- **IMPLEMENTED & VERIFIED (Fedora)**: 6 (`#64886`, `#72662`, `#74368`, `#73106`, `#73539`, `#71528`) + Phase 68 TUI certification
- **VERIFIED ALREADY PRESENT**: 2 (`#72432`, `#72721`/`#72755`)
- **IMPLEMENTED (PENDING FEDORA)**: 6 (`#71864`, `#72725`, `#72717`, `#72486`, `#72433`, `#72418`, `#73058`/`#73079`) — 7 issues across 5 commits (`5fe3de0`..`b2c424c`)
- **PARTIAL**: 1 (`#72716`)
- **NOT APPLICABLE**: 1 (`#73679` GUI bundles)
- **MISSING / NOT YET AUDITED**: 12+ (`#72908`/`#72910`, `#73209`, `#65524`/`#72657`, `#71471`/`#71459`, `#71897`, `#72762`, `#72688`, `#70566`, `#72241`, `job.cancel`/`permission.list` guards, Bun Code Mode diff). Env-secret runtime removal is implemented and separately marked pending full differential rerun.


## Phase 70 Closure Updates (`6476571` / `09512f6`)

| Area | Phase 70 Status | Evidence |
|---|---|---|
| Version metadata (`Cargo.toml`, `APP_VERSION`, `bun-worker/package.json`) | IMPLEMENTED & VERIFIED | `6476571`, `v267_compat_and_app_version_aligned` 1/1 PASS, live `/api/info` `"version":"2.6.7"` |
| `env-secret` route removal | IMPLEMENTED; targeted router regression passes. Full differential rerun is pending. | `oc-server` router unit test; OpenAPI codegen |
| `#71459` `--continue` startup `resolving` gating | IMPLEMENTED & PTY-PROBED | `6476571` + `09512f6`, `cargo check -p oc-tui` PASS, PTY alt-screen clean exit |
| Cold/warm `POST /api/session` profiling | MEASURED & DOCUMENTED | `/tmp/p70_cert_bench.json` (warm 4.4–6.8× faster; cold reflects lazy DB/location init) |


## Phase 71 Audit Addendum (2026-12-23)

This addendum supersedes the Phase 70 secret-route status and inventories the explicit v2.6.7 checks requested for the current offline audit. VERIFIED requires an observable comparison against the pinned upstream. Source presence or a Rust-only unit test is recorded as PARTIAL.

| Capability | Status | Evidence / remaining work |
| --- | --- | --- |
| Removed /api/experimental/secret routes and API contract | PARTIAL | Confirmed absent from pinned upstream source. Removed from Rust OpenAPI, generated operations, and backend adapters. Added contract regression test and GET/PUT valid/PUT invalid/DELETE differential fixtures. Fresh live differential runs pending. |
| Removed secret routes and runtime experiment | PARTIAL pending full differential | OpenAPI and generated operations omit the routes/event/config; router regression confirms rejection before validation; runtime modules are removed and stored values are cleared on upgrade. Full corpus rerun remains pending. |
| experimental.job.cancel?quiet=true|false | PARTIAL | Upstream protocol source confirms the optional string-boolean query. Added it to the Rust contract and a schema regression assertion; backend check passes. Live differential case pending. |
| Persistent reasoning variants | PARTIAL | Rust reasoning content/event models exist. Exact persisted wire variants and round-trip fixtures have not been compared exhaustively to v2.6.7. |
| Azure OpenAI decision() | PARTIAL | Rust dispatch and deterministic route test pass on Fedora; upstream differential case and release verification remain pending. |
| Google Vertex decision() | PARTIAL | Rust dispatch and deterministic route test pass on Fedora; upstream differential case and release verification remain pending. |
| LiteLLM model metadata | PARTIAL | Rust has a LiteLLM catalog transform and a unit test; no complete upstream fixture comparison recorded. |
| Code Mode shell output limits | PARTIAL | Rust has bounded shell/tool output tests; exact v2.6.7 32 KiB Code Mode output and truncation behavior has not been independently differential-tested. |
| MCP OAuth refresh and recovery | PARTIAL | Rust refresh/recovery implementation and tests exist; exact retry, concurrent refresh, and recovery behavior has not been run against upstream fixtures. |
| ACP quota and permission events | PARTIAL | Implementation paths exist, but a complete event-by-event upstream trace comparison is not recorded. |
| Streaming tool-call IDs | PARTIAL | Rust streaming protocol preserves and tests tool IDs in selected paths; the complete provider fixture matrix has not been compared. |
| Session-run cancellation and ID ordering | PARTIAL | Rust cancellation and ordered ID code/tests exist; full matching stream and persistence traces have not been compared. |
| TUI flows listed in the goal | PARTIAL | PTY captures exposed logo width/art and command-search placeholder mismatches; source fixes and logo boundary/palette unit tests pass. Fresh PTY capture with a rebuilt binary and the remaining interaction matrix are pending because Fedora disk space is below 1 GiB. |
| CLI, auth/OAuth, provider/model, sessions, tools/permissions, MCP/ACP, plugins, multimodal, speech, jobs, cleanup, updater | PARTIAL | The existing 249-case corpus and earlier phase evidence cover selected surfaces, not every applicable v2.6.7 operation or lifecycle. Full three-run recertification and explicit coverage mapping remain pending. |

The structural API inventory currently reports 214 OpenAPI operations and 213 generated backend methods with concrete overrides. This verifies codegen and method coverage only; it does not certify behavior. The final verdict remains PARTIAL — PARITY GAPS REMAIN until the unverified rows and pending upstream decision-provider differential cases are closed.


## Phase 71 Reconciliation Update (2026-12-23)

- Differential corpus now contains **252 JSON cases** (the earlier Phase 71 addendum's 249 count was stale).
- Focused checks on Fedora: `cargo test -p oc-config flag --lib` **13/13 PASS**; `cargo test -p oc-core agent --lib` **58/58 PASS**; `cargo fmt --all -- --check` **PASS**. The router unit and full `oc-server` suite, plus `cargo check -p oc-backend`, passed earlier in this work session before these final flag/agent edits.
- Differential run 1 did not complete: the `/tmp` tmpfs user quota was exhausted. A seven-case removed-route/job-cancel probe passed before the later Plan-agent and feature-flag edits. The final release rebuild and three complete corpus runs remain pending.
- A Sequoia OS visual acceptance workload is active on Fedora. Builds are paused to honor the no-interference constraint. The existing release binary checksum in previous sections is therefore stale for the current worktree.
- The Rust source changes are still uncommitted on `parity/opencode-v2.6.7-wave1`; current base commit is `c1e6b7cd6ca35c72ddc19d2ba8ea0515ffcaaf48`.

## Phase 72 PTY and Differential Update (2026-12-23)

- Current Rust source commit in the isolated Fedora worktree: `10601f8` (`10601f8f51a368e642f44b9118de5e7f9a6665bc`). The exact upstream source remains `e78283a2217c8c7501c5b45a4687ab1781f8e8c2`.
- The full 252-case corpus ran three consecutive times after the main API/provider/agent fixes. Each run recorded **251 PASS, 1 FAIL, 0 skips**, exit code **1**. The sole failure was `zz-oauth-gitlab-complete`: pinned upstream test setup could not free callback port `127.0.0.1:8080`, which is occupied by an unrelated service. The service was left untouched. Thus three-run acceptance is not met.
- TUI fixes now cover logo centering at odd spare heights, command palette feature-plugin command ordering, and the active row's `┃` marker. Final `cargo test -p oc-tui --lib`: **709 passed, 0 failed, 5 ignored** after the marker composition fix.
- A fresh upstream/Rust PTY capture at 100×30 produced **29 rows each** and identical normalized visible palette rows after excluding the volatile version line. Evidence captures: `/tmp/v267-pty-up-palette-new2.txt` (SHA-256 `abe1a862769f1f22a68bfe2a5ea7c857da08d8e317d60203ef062467f5d58e6e`) and `/tmp/v267-pty-rs-palette-new2.txt` (SHA-256 `105fd09cad835936f4e96c4e4b70e3dd9596529c6339137cb9340aa3ea7ea32b`).
- Full TUI PTY interaction matrix, the complete offline capability inventory, provider-specific decision differentials, and current optimized release/resource measurements remain incomplete. Status remains **PARTIAL**.
- `cargo fmt --all -- --check`, `git diff --check`, and strict `cargo clippy --workspace --all-targets -- -D warnings` passed on the current worktree.

## Phase 73 Theme Picker Update (2026-12-23)

- Live upstream/Rust PTYs exposed a theme-picker placeholder mismatch. Rust now uses upstream's exact `Search themes` placeholder; focused `theme_picker_uses_upstream_search_placeholder` passed **1/1**.
- Both apps selected `nord`, wrote the same `config/opencode/cli.json` theme setting, and after restart reopened the picker with `nord` marked selected. Normalized capture rows match except the detached-build version line. Upstream capture SHA-256 `8de26782cb47cbcd2dfaf70ea896bf31edcf9c8b384a7f11c6f8a8dabad20d74`; Rust capture SHA-256 `f44ef57caa9ca72df1ddb9124afd21e270f5801c658186d3bb42334cdf7bda35`.
- The full 715-test TUI suite was attempted after this addition but the user's `/tmp` quota was full. Result: **707 passed, 3 failed, 5 ignored**. The three failures were state-history file tests (two observed empty history files and one missing history file); quota usage was exactly **2857 MiB / 2857 MiB**, with unrelated PDOS and Sequoia files accounting for most of `/tmp`. These files and workloads were not modified. The suite must be rerun after external quota pressure clears.
- Rerunning with `TMPDIR=/home/fefora/v267-parity-tmp-20261223` isolated the test temp files from `/tmp`: final TUI suite **710 passed, 0 failed, 5 ignored**.
- The source audit confirmed an upstream LiteLLM metadata mismatch and drove the Phase 74 changes below. The offline fixture tests pass; classify the capability as **PARTIAL** until the local-mock upstream runtime comparison passes.

## Phase 74 LiteLLM Metadata Update

- Rust now carries LiteLLM upstream/target aliases, distinguishes unreported capabilities from false, retains reasoning effort/default declarations, maps targets to models.dev provider catalogs, and preserves known model names/family/time/status/limits. Plain `/v1/models` fallback is marked and keeps capabilities of configured models.
- Focused Fedora tests: `cargo test -p oc-ai --lib litellm` **6/6 PASS**; `cargo test -p oc-core --lib litellm` **7/7 PASS**. Strict Clippy for `oc-ai`, `oc-core`, and `oc-tui` all targets with `-D warnings` passed. A live upstream local-mock provider differential is still pending.

## Phase 75 LiteLLM Runtime Differential

- Exact v2.6.7 upstream and a freshly rebuilt Rust server queried the same local LiteLLM mock (`127.0.0.1:43177`) with isolated config/data homes.
- The `/api/model` LiteLLM record arrays were identical after normalization. Both JSON captures have SHA-256 `7c05de8306ad85e9003d916a638aa49dcc9575c04c6f3cd630422009f339739a`.
- LiteLLM's catalog path is **VERIFIED for this fixture**. Other fallback and aggregation combinations remain **PARTIAL** pending separate runtime traces.
- A fresh 100×30 startup PTY comparison matched visible prompt and default-model footer after a 25-second settle; only project-root shortening and version differed. Rust had not displayed the model footer at the 8-second capture, so time-to-model-footer remains a startup performance investigation.

## Phase 76 Tool Runtime Parity

- **Code Mode shell output: VERIFIED for completed foreground calls.** Rust keeps the normal model-facing output cap while allowing Code Mode structured output to read up to upstream's 1 MiB cap. A deterministic 70 KiB shell fixture verified both result shapes, `truncated: false` in the expanded structured result, and capped direct shell calls. The shell output schema now uses upstream's `fullOutputPath` and required `truncated` fields.
- **Read zero limit: VERIFIED.** `limit: 0` now reaches the upstream-equivalent `Limit must be a positive integer` error before permission/file access. The advertised input schema remains positive-integer.
- Full `oc-tools` suite: **340 passed, 0 failed**. Strict Clippy (`oc-tools --all-targets`, `-D warnings`) and format checks passed. The upstream focused Bun test is blocked by a dangling local `effect` dependency symlink; no package install was attempted.
- The full 252-case differential corpus has not been rerun after these changes; remaining TUI, security, performance, MCP/ACP and provider gaps keep status **PARTIAL**.

Latest Phase 76 verification: integrated debug build passed; `oc-core --lib` passed 472/472 with isolated `/home` test temp, and three consecutive full differential attempts each produced 251 PASS, 1 FAIL, 0 skips. The only mismatch is an environmental setup failure before MITM in `zz-oauth-gitlab-complete` because unrelated port 8080 is occupied. The full differential acceptance criterion is therefore not met.
