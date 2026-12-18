# OpenCode Rust (`opencode-rs`) — v2.6.0 Parity Audit

- **Upstream Reference**: `https://github.com/anomalyco/opencode.git`
- **Pinned Tag**: `v2.6.0`
- **Pinned Commit**: `9399e28ed575268f8fedd04d790b7c32c0352b54`
- **Workspace Version**: `2.6.0`

## 1. HTTP & OpenAPI Surface (217 operations / 216 engine methods)

All 216 `oc_server::generated::Backend` engine methods have concrete backend implementations in `crates/oc-backend/src/` (0 unimplemented stubs, 0 documented API gaps), verified by `node scripts/parity-inventory.mjs` and `python3 crates/oc-server/codegen/gen.py --check`.

| Operation | Route | Status | Rust Implementation |
| --- | --- | --- | --- |
| `experimental_session_asset` | `GET /api/experimental/session/{sessionID}/asset` | Completed | `crates/oc-backend/src/backend/sessions.rs`, `crates/oc-core/src/storage/migrations.rs` |
| `experimental_automation_update` | `PATCH /api/experimental/automation/{automationID}` | Completed | `crates/oc-backend/src/automations.rs`, `crates/oc-core/src/automation/crud.rs` |
| `experimental_generate_speech` | `POST /api/experimental/generate/speech` | Completed | `crates/oc-backend/src/backend/generate.rs`, `crates/oc-ai/src/speech.rs`, `crates/oc-core/src/generate.rs` |
| `experimental_generate_transcription` | `POST /api/experimental/generate/transcription` | Completed | `crates/oc-backend/src/backend/generate.rs`, `crates/oc-ai/src/speech.rs`, `crates/oc-core/src/generate.rs` |
| `location.scratch` & Job Model | `POST /api/location`, `JobInfo` | Completed | Commit `0f2de59`, `crates/oc-schema`, `crates/oc-backend` |

## 2. Subsystem Parity Matrix

### Completed

- **Repository Validation (Priority 0)**: Stale `crates/ocd/` pycache removed; explicit 17-member Cargo workspace validated (`05cb7cc`).
- **Differential Harness & Corpus (Priority 2 — Infrastructure)**: Workspace bumped to `2.6.0`; `scripts/differential/run.mjs` and `.github/workflows/differential.yml` updated to `v2.6.0` (`oc-ref-260`); corpus expanded from 244 to **249 cases** (`823830f`); `--selftest` verified.
- **Code Mode (Priority 3)**:
  - Erasable TypeScript annotation stripping fallback in `crates/oc-codemode/src/codemode/parse.rs` (`ts_erase_tests`: 2/2 passed).
  - `ArrayBuffer`/TypedArray boundary rejection diagnostics in `crates/oc-codemode/src/tool_runtime/calls.rs:284`.
  - `sessionID` global binding in one-shot and persistent REPL (`crates/oc-core/src/codemode/execute.rs`).
  - Direct tools callable from Code Mode execution while preserving `catalog_inventory` (`crates/oc-core/src/codemode.rs`).
  - Per-session `globalThis` isolation (`crates/oc-codemode/src/repl/actor.rs`, `repl/tests.rs`).
- **MCP (Priority 4)**:
  - Transient resource-read retry (`retrying` 250ms/1000ms) in `crates/oc-mcp/src/connection/calls.rs` (`c334924`).
  - `mcp_skills: true` enabled by default (`crates/oc-core/src/mcp.rs:168`); `server:skill` registration & disambiguation (`crates/oc-core/src/mcp/skills.rs`).
  - Full MCP tool descriptions preserved without truncation (`crates/oc-mcp/src/types.rs`).
  - HTTP 404 / uninitialized session reconnect + retry once (`crates/oc-mcp/src/connection.rs`, `crates/oc-mcp/src/link.rs`).
  - Connection pooling (`crates/oc-mcp/src/pool/`) and MCP Apps (`mcp-app-call`, `mcp-app-resource`).
- **Video & Media (Priority 5)**:
  - Meta Muse Video 2 (`@opencode/ai/providers/meta/videos`) in `crates/oc-ai/src/video/meta.rs` and `crates/oc-ai/src/providers/media/video.rs` (`video::meta::tests`: 2/2 passed).
  - xAI video cancellation (`DELETE /videos/{id}`) in `crates/oc-ai/src/video/xai.rs` (`video::xai::tests`: 1/1 passed).
  - Live video generation progress persisted during polling (`crates/oc-core/src/video_generation/poll.rs`).
  - Durable job persistence, startup recovery (`recover_video_jobs`), and job cancellation (`generate_video_cancel`) in `crates/oc-core/src/video_generation/mod.rs`.
- **Security & Reliability (Priority 6)**:
  - Cross-origin credentialed media redirect header stripping (`fetch_credentialed_media` + `redirect_security_tests` in `crates/oc-core/src/video_generation/poll.rs`).
  - Account-switch provider-specific request state drop (`to_request_messages_for_account` + `account_switch_tests` in `crates/oc-core/src/lower.rs`).
  - Git snapshot `tooBroad` guard for `$HOME`, `/`, and data directories (`crates/oc-git/src/snapshot.rs:110`).
  - Automation leader lease guard when automations are disabled (`has_enabled_active_rows` in `crates/oc-core/src/automation/scheduler.rs`).
- **TUI Parity (Priority 7)**:
  - Running `codemode`, `image`, and `video` jobs surfaced in composer/footer and cancellable via `ctrl+d` (`crates/oc-tui/src/app/composer/entries.rs`, `actions.rs`).
  - Prompt cache hit rate percentage in turn usage (`crates/oc-tui/src/ui/transcript/groups.rs`).
  - Direct-child subagent spend and session family cost (`crates/oc-tui/src/app/view/prompt_status.rs`).

### Remaining / In Verification

- **Batch 3 Differential Fixes (Committed, Awaiting Fedora Re-Verification)**:
  - `agent-list`: updated `assets/prompt/agent/explore.txt` line 6 to match upstream `v2.6.0` (`packages/core/src/plugin/agent.ts:13`).
  - `integration-list` & `zz-wellknown-list`: added `register_kong` (`"Kong AI Gateway"`, `"Kong API key"` with `baseURL` form when unset, and `KONG_API_KEY` env method) in `crates/oc-core/src/integrations.rs`.
  - `session-context-raw` & `session-context-usage`: updated `crates/oc-codemode/src/catalog/{mod.rs,render.rs}` to the `v2.6.0` Code Mode catalog layout (`## Tools`, `Other tools`, `## Namespaces`, indentation, and `first_sentence` summaries) and pinned `generate_image` and `generate_video`.
  - `opencode.session.create` (in `opencode` Code Mode namespace) is not yet implemented in `crates/oc-tools/src/tools/opencode.rs`.
- **Native Gateway Adapters**: Native first-class adapters for **Portkey** and **Bifrost** are not yet standalone modules in `crates/oc-ai/src/providers/` (currently usable via OpenAI-compatible custom baseURL/headers). **Kong AI Gateway** integration registration is now added in `crates/oc-core/src/integrations.rs`.
- **Perplexity Native Provider**: Supported via `@ai-sdk/perplexity` bridge (`crates/oc-ai/src/aisdk/tests.rs`); native Rust protocol adapter not yet added.
- **GPT-6.3 Astra Catalog Entry**: `gpt-6-astra` and `gpt-6.2-astra` + `assets/prompt/system/gpt-astra.txt` are present (`crates/oc-ai/src/catalog/openai.rs`, `crates/oc-core/src/prompt.rs`); explicit `gpt-6.3-astra` catalog ID can be added when upstream catalog JSON is refreshed.

### Live Verification Status

- **Passed (macOS static checks)**: `cargo fmt --all -- --check`, `python3 crates/oc-server/codegen/gen.py --check`, `node scripts/parity-inventory.mjs` (217 operations, 216/216 implemented, 0 stubs), and `node scripts/differential/run.mjs --selftest`.
- **Passed (Fedora baseline before differential fixes)**: all 17 workspace crates passed tests (`oc-config`: 134/0, `oc-core --lib`: 467/0, `oc-server`: 75/0, `oc-storage`: 12/0, `oc-tui`: 706/0/5 ignored, `opencode-rs`: 145/0) and `cargo clippy --locked --workspace --all-targets -- -D warnings` (0 warnings).
- **Differential Progress (Fedora against `v2.6.0` `/home/fefora/oc-ref-260`)**:
  - Baseline 249-case run: **234 PASS / 15 FAIL**.
  - After Batch 1 fixes (`15` cases re-run): **8 PASS / 7 FAIL** (`command-list`, `feature-flags`, `model-list`, `plugin-gui-missing`, `session-asset-disabled`, `session-list`, `skill-list`, `websearch-providers` passed).
  - After Batch 2 fixes (`7` cases re-run, `-j 4` debug build #2 exit `0`): **2 PASS / 5 FAIL** (`location-scratch`, `plugin-list` passed).
  - After Batch 3 + `plan` mode fix (`agent.rs`, `-j 4` Build #5 exit `0`, smoke check `--version`/`--help` passed, full **249-case live sweep** `/tmp/oc-diff-all.log`): **245 PASS / 4 FAIL** (`agent-list`, `integration-list`, and `zz-wellknown-list` all passed).
    - `zz-oauth-gitlab-complete`: port 8080 collision (`setup wait-callback-port-free [upstream]: port 8080 never became free`).
    - `model-list`: `$.data[4].limit.context` (`upstream=400000` vs `port=1050000`; Fedora `oc-port` is `2.6.3` running against `oc-ref-260`).
    - `session-context-raw` & `session-context-usage`: `core/codemode` `6989` vs `8074` (`opencode.session.create` not yet implemented in `crates/oc-tools/src/tools/opencode.rs`, plus Fedora's `2.6.3` `core/temp-dir` split against `oc-ref-260`).
- **Not Yet Run**: modified-crate unit tests on the latest Build #5 binary (`oc-ai`, `oc-tools`, `oc-codemode`, `oc-core`) and Fedora `-j 4` release build.
- **Skipped**: `cargo-audit` (not installed on Fedora).
- **Not Tested**: Windows native build verification.

### Out of Scope (Desktop / Web UI)

- Official Rune Desktop / Web UI (Electron/SolidJS/React web app views, desktop window chrome, web-only modals) is explicitly out of scope for this Rust CLI/TUI/server port.
