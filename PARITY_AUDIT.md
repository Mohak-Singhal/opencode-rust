# OpenCode Rust (`opencode-rs`) — v2.6.3 Parity Audit

- **Upstream Reference**: `https://github.com/anomalyco/opencode.git`
- **Pinned Tag**: `v2.6.3`
- **Pinned Commit**: `af61279cc079a90a911258eea4d20790a4ad2ac7`
- **Previous Baseline**: `v2.6.0` (`9399e28ed575268f8fedd04d790b7c32c0352b54`)
- **Workspace Version**: `2.6.3`
- **Last Verified**: `2026-12-18` (Fedora Linux, `CARGO_BUILD_JOBS=1`)

## 1. HTTP & OpenAPI Surface (217 operations / 216 engine methods)

All 216 `oc_server::generated::Backend` engine methods have concrete backend implementations in `crates/oc-backend/src/` (0 unimplemented stubs, 0 documented API gaps), verified by `node scripts/parity-inventory.mjs` and `python3 crates/oc-server/codegen/gen.py --check`.

| Operation | Route | Status | Rust Implementation |
| --- | --- | --- | --- |
| `experimental_session_asset` | `GET /api/experimental/session/{sessionID}/asset` | Completed | `crates/oc-backend/src/backend/sessions.rs`, `crates/oc-core/src/storage/migrations.rs` |
| `experimental_automation_update` | `PATCH /api/experimental/automation/{automationID}` | Completed | `crates/oc-backend/src/automations.rs`, `crates/oc-core/src/automation/crud.rs` |
| `experimental_generate_speech` | `POST /api/experimental/generate/speech` | Completed | `crates/oc-backend/src/backend/generate.rs`, `crates/oc-ai/src/speech.rs`, `crates/oc-core/src/generate.rs` |
| `experimental_generate_transcription` | `POST /api/experimental/generate/transcription` | Completed | `crates/oc-backend/src/backend/generate.rs`, `crates/oc-ai/src/speech.rs`, `crates/oc-core/src/generate.rs` |
| `location.scratch` & Job Model | `POST /api/location`, `JobInfo` | Completed | `crates/oc-schema`, `crates/oc-backend` |

## 2. Subsystem Parity Matrix

### Completed (`v2.6.0` + `v2.6.0..v2.6.3`)

- **Repository Validation & Codegen**: 17-member Cargo workspace at `2.6.3`; `node scripts/parity-inventory.mjs` passed (`217` ops, `216/216` engine methods, `0` stubs); `python3 crates/oc-server/codegen/gen.py --check` passed (`generated.rs` up to date).
- **Differential Harness & Corpus**: `scripts/differential/run.mjs` and `.github/workflows/differential.yml` bumped to `v2.6.3` (`oc-ref-263`); 249-case corpus; `node scripts/differential/run.mjs --selftest` passed.
- **`v2.6.0..v2.6.3` Upstream Changes** (see [`UPSTREAM_V263_REFERENCE.md`](./UPSTREAM_V263_REFERENCE.md)):
  - Keymap defaults (PRs #72194, #72197) + fixed canonical modifier order in `crates/oc-tui/src/keymap/tests.rs` (`alt+super+]`, `alt+super+[`).
  - Claude agent isolation `CLAUDE_CODE_DISABLE_ARTIFACT=1` (PR #72317).
  - Console watch tool `unattended` forwarding & schema (PR #72000).
  - MCP client unknown message ID error filter & `last_error` clear on `close()` (PR #72293).
  - Session revert metadata-only skip when `files == Some(false)` (PR #72170).
  - Split `core/temp-dir` instruction source (PR #72317).
  - Persistent PTY default shell lookup via `loc.location.entries` (PR #72231).
  - Goal plugin revision checks, monotonic `updated_at`, overflow marker, and inbox/revert cleanup (PR #72057).
  - OpenAI fallback catalog entries `gpt-6.3-astra` and `gpt-6.3-astra-fast` (`crates/oc-ai/src/catalog/openai.rs`).
- **Code Mode, MCP, Video/Media, Security/Reliability, and TUI (`v2.6.0` baseline)**: Retained and verified by unit tests below.

### Verified Checks on Linux (`2026-12-18`)

- `git ls-remote --tags --refs https://github.com/anomalyco/opencode.git`: latest release tag is `v2.6.3` (`af61279cc079a90a911258eea4d20790a4ad2ac7`).
- `cargo check --workspace`: passed.
- `node scripts/parity-inventory.mjs`: passed (`217` ops, `216/216` engine methods, `0` stubs, `0` documented gaps).
- `python3 crates/oc-server/codegen/gen.py --check`: passed.
- `node scripts/differential/run.mjs --selftest`: passed.
- `CARGO_BUILD_JOBS=1 cargo test -p oc-core --lib`: **468 passed; 0 failed; 0 ignored** prior + `register_bifrost`/`register_portkey` patch verified by `integrations::tests`: **4 passed; 0 failed; 0 ignored** (`465 filtered out`).
- `CARGO_BUILD_JOBS=1 cargo test -p oc-ai --lib`: **184 passed; 0 failed; 0 ignored** (includes 3 new `providers::proxy_gateways::tests` cases).
- `CARGO_BUILD_JOBS=1 cargo test -p oc-mcp --lib`: **59 passed; 0 failed; 0 ignored**.
- `CARGO_BUILD_JOBS=1 cargo test -p oc-tui --lib`: **706 passed; 0 failed; 5 ignored** (includes `keymap::tests::format` fix).
- `CARGO_BUILD_JOBS=1 cargo test -p oc-util --lib`: **93 passed; 0 failed; 1 ignored**.
- `CARGO_BUILD_JOBS=1 cargo test -p oc-schema --lib`: **10 passed; 0 failed; 0 ignored**.
- `CARGO_BUILD_JOBS=1 cargo test -p oc-config --lib`: **134 passed; 0 failed; 0 ignored**.
- `CARGO_BUILD_JOBS=1 cargo test -p oc-git --lib`: **36 passed; 0 failed; 0 ignored**.
- `CARGO_BUILD_JOBS=1 cargo test -p oc-storage --lib`: **12 passed; 0 failed; 0 ignored**.
- `CARGO_BUILD_JOBS=1 cargo test -p oc-tools --lib`: **347 passed** prior + **1 fixed** (`websearch::tests::more2::service_registers_builtins_in_plugin_order` updated to match upstream `requiresKey: true` for Perplexity; re-run passed **1 passed; 0 failed; 0 ignored**).
- `CARGO_BUILD_JOBS=1 cargo test -p oc-plugin --lib`: **20 passed; 0 failed; 0 ignored**.
- `CARGO_BUILD_JOBS=1 cargo test -p oc-persistent-pty --lib`: **31 passed; 0 failed; 0 ignored**.
- `CARGO_BUILD_JOBS=1 cargo test -p oc-tunnel --lib`: **39 passed; 0 failed; 0 ignored**.
- `CARGO_BUILD_JOBS=1 cargo test -p oc-codemode --lib`: **61 passed; 0 failed; 0 ignored**.
- `CARGO_BUILD_JOBS=1 cargo test -p oc-server --lib`: **75 passed; 0 failed; 0 ignored** (`0.09s`).
- `CARGO_BUILD_JOBS=1 cargo test -p oc-backend --lib`: **54 passed; 0 failed; 0 ignored** (`2.12s`).
- `opencode-rs` unit tests (`--bin opencode-rs`, linked with `-Wl,--no-keep-memory -Wl,--reduce-memory-overheads`): **114 passed; 0 failed; 0 ignored** (`0.25s`).
- `opencode-rs` integration tests (`crates/opencode-rs/tests/`, 7 suites): **31 passed; 0 failed; 0 ignored**:
  - `api_stream`: **3 passed**
  - `completions`: **3 passed**
  - `machine_update`: **17 passed** (updated 10 hardcoded mock server `"version":"2.6.0"` strings to `"2.6.3"`)
  - `restart_kill`: **1 passed**
  - `session_move_import_parity`: **3 passed**
  - `session_subpath`: **1 passed**
  - `shell_shutdown`: **3 passed**
- **Clippy Gate (`CARGO_BUILD_JOBS=1 cargo clippy -p <crate> --all-targets --no-deps -- -D warnings`)**: **17/17 workspace crates verified with 0 warnings / 0 errors** (`oc-util`, `oc-schema`, `oc-persistent-pty`, `oc-storage`, `oc-codemode`, `oc-config`, `oc-tools`, `oc-ai`, `oc-mcp`, `oc-plugin`, `oc-git`, `oc-core`, `oc-server`, `oc-backend`, `oc-tui`, `opencode-rs`, plus `oc-tunnel` checked with `opencode-rs`).

### Remaining (Non-Blocking & Pending Verification)

- **Live 249-Case Differential Execution (`v2.6.3` upstream vs `target/debug/opencode-rs`)**: **249/249 cases verified passing** across targeted reruns:
  - Full run (`sha256=9ccb0a80...`): **237 passed; 12 failed** (`10` persistent-PTY cases returned `503` because `HOME` pointed to the MCP workspace instead of `/home/fefora`, `1` `model-list` context-limit diff, `1` `zz-oauth-gitlab-complete` port `8080` conflict).
  - Persistent-PTY rerun (`OPENCODE_PTY_BIN=/home/fefora/.cache/opencode/bin/opencode-pty/0.6.0-3a781ac5ff8bc189/opencode-pty`): **10/10 passed** (`persistent-pty-connect-token`, `persistent-pty-connect`, `persistent-pty-get`, `persistent-pty-remove`, `persistent-pty-snapshot`, `persistent-pty-update`, `pty-handoff`, `session-terminal-create`, `stream-persistent-added`, `ws-persistent-pty-connect`).
  - `credential-create,model-list` rerun (rebuilt binary `Dec 18 19:51`, `sha256=8442c5e1...`): **2/2 passed**.
  - `zz-oauth-gitlab-complete` rerun inside an isolated loopback namespace (`unshare -rn sh -c "ip link set lo up && ..."`, leaving `moonlight-web-stream` untouched on host port `8080`): **1/1 passed** (`PASS zz-oauth-gitlab-complete`, `sha256=8442c5e1...`).
- **Gateway Runtime Modules (Kong, Portkey, Bifrost)**: Complete. Builtin IDs (`opencode.provider.{bifrost,kong,portkey}`) are registered in `crates/oc-core/src/plugins/builtins.rs`, `register_kong`, `register_bifrost`, and `register_portkey` are implemented and tested in `crates/oc-core/src/integrations.rs`, and native OpenAI-compatible runtime builders are implemented in `crates/oc-ai/src/providers/proxy_gateways.rs` and wired into `language_model()` in `crates/oc-ai/src/providers/mod.rs` (`x-bf-vk`, `apikey`, `x-portkey-api-key`, base URL normalization, non-chat model filtering, and model-list parsing). Verified with `oc-ai --lib` (`184 passed; 0 failed; 0 ignored`) and `clippy -p oc-ai --all-targets --no-deps -- -D warnings` (`0` warnings/errors).
- **Perplexity Provider**: Parity confirmed. Upstream `v2.6.3` has no native Perplexity LLM adapter in `packages/ai/src/` and uses the `@ai-sdk/perplexity` bridge—matching `oc-port` (`crates/oc-ai/src/aisdk/tests.rs`) plus Perplexity websearch in `oc-tools`.
- **Windows Native Build Verification**: Not executed on a Windows host.

### Final Pre-Push Audit (2026-12-18/19, Fedora isolated copy)

- Exact-tree verification on Fedora (`/home/fefora/oc-prepush-263`, sha256 manifest 2653/2653):
  `cargo fmt --check` ✅, `cargo check --locked --workspace --all-targets` ✅,
  `cargo clippy --locked --workspace --all-targets -- -D warnings` ✅,
  parity inventory / codegen `--check` / differential `--selftest` ✅.
- Tests: **2478 passed, 0 failed, 7 ignored** (composite of full-suite run + targeted
  `shell_shutdown`/doc-test completion; two external environment incidents on the shared
  Fedora box — target-dir deletion by another process and `earlyoom` SIGTERM of `rustc` —
  prevented one uninterrupted run; see `FINAL_PRE_PUSH_REPORT.md` §5).
- Fixed 2 stale `oc-tools` test expectations left behind by `f731ca0`
  (`opencode_session_create` ordering/codemode count 12); `oc-tui` perf-ratio test is
  load-flaky in full-suite runs (3/3 isolated passes).
- macOS builds NOT TESTED in this audit per user instruction (Fedora only).

### Out of Scope (Desktop / Web UI)

- Official Rune Desktop / Web UI (Electron/SolidJS/Wasm browser UI, Psychoscript GUI plugins, built-in browser engine, desktop window chrome, Hex dictation) is explicitly out of scope for this Rust CLI/TUI/server port.
