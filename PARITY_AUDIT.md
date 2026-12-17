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

### Remaining (Non-Blocking Provider/Catalog Enhancements)

- **Native Gateway Adapters**: Native first-class adapters for **Kong AI Gateway**, **Portkey**, and **Bifrost** are not yet standalone modules in `crates/oc-ai/src/providers/` (currently usable via OpenAI-compatible custom baseURL/headers).
- **Perplexity Native Provider**: Supported via `@ai-sdk/perplexity` bridge (`crates/oc-ai/src/aisdk/tests.rs`); native Rust protocol adapter not yet added.
- **GPT-6.3 Astra Catalog Entry**: `gpt-6-astra` and `gpt-6.2-astra` + `assets/prompt/system/gpt-astra.txt` are present (`crates/oc-ai/src/catalog/openai.rs`, `crates/oc-core/src/prompt.rs`); explicit `gpt-6.3-astra` catalog ID can be added when upstream catalog JSON is refreshed.

### Blocked (Environment / Host Constraints)

- **Live 249-Case Differential Execution & Full Linux Workspace Test Suite**: Blocked in the current session because the remote Fedora Linux compute host (`/home/fefora/oc-port`, `/home/fefora/oc-ref-260`) is unreachable from this session and local macOS `/` disk has ~1.2 GiB free (insufficient for full-workspace debug test linking and release binary build).
- **Windows Native Build Verification**: Not executed on a Windows host in this session.

### Out of Scope (Desktop / Web UI)

- Official Rune Desktop / Web UI (Electron/SolidJS/React web app views, desktop window chrome, web-only modals) is explicitly out of scope for this Rust CLI/TUI/server port.
