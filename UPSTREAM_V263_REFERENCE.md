# OpenCode Upstream `v2.6.3` Reference

- **Upstream Repository**: `https://github.com/anomalyco/opencode.git`
- **Previous Baseline**: `v2.6.0` (`9399e28ed575268f8fedd04d790b7c32c0352b54`)
- **Current Pinned Tag**: `v2.6.3` (`af61279cc079a90a911258eea4d20790a4ad2ac7`)
- **Local Reference Checkout**: `/home/fefora/oc-ref-263`
- **OpenAPI Surface**: `217` operations in both `v2.6.0` and `v2.6.3` (`0` added, `0` removed); `216/216` engine methods implemented (`0` stubs).

## Ported `v2.6.0..v2.6.3` Changes

| Upstream Area / PR | Summary | `oc-port` Location |
| --- | --- | --- |
| Workspace & differential version | Bump workspace and harness references from `2.6.0` to `2.6.3` | `Cargo.toml`, `scripts/differential/run.mjs`, `.github/workflows/differential.yml` |
| Keymap defaults (PRs #72194, #72197) | `command.palette.show` -> `ctrl+p,ctrl+shift+p,super+k`; `session.message.user.next` -> `super+alt+]`; `session.message.user.previous` -> `super+alt+[` | `crates/oc-tui/src/keymap/defs.rs`, `crates/oc-tui/src/keymap/tests.rs` |
| Claude agent isolation (PR #72317) | Add `CLAUDE_CODE_DISABLE_ARTIFACT=1` to `ISOLATION_ENV` (12 entries) | `crates/oc-core/src/claude_agent/sessions/isolation.rs` |
| Console watch tool & schema (PR #72000) | Update `watch` description for re-watch / `unattended: true`; add `unattended` schema description and forward `unattended` in `WatchTool::run` | `crates/oc-core/src/console/watches/tools.rs`, `assets/console/watch-tools.json` |
| MCP client error handling (PR #72293) | Ignore `"Received a response for an unknown message ID:"` in `onerror`; clear `last_error` when initiating `close()` | `crates/oc-mcp/src/connection/handshake.rs`, `crates/oc-mcp/src/connection.rs` |
| Session revert metadata-only skip (PR #72170) | Skip snapshot capture, assistant scan, and snapshot diff when `files == Some(false)` | `crates/oc-backend/src/sessions/revert.rs` |
| Split `core/temp-dir` instruction source (PR #72317) | Extract `temp_dir_source` from `environment_source_with_cwd` | `crates/oc-core/src/instructions/environment.rs`, `crates/oc-core/src/instructions.rs`, `crates/oc-core/src/runner/context/split1.rs`, `crates/oc-core/src/instructions/tests.rs` |
| Persistent PTY shell default (PR #72231) | Resolve configured shell from `loc.location.entries` when `input.command` is `None` | `crates/oc-backend/src/backend/persistent_pty.rs` |
| Goal plugin reliability (PR #72057) | Revision-checked `replace(Option<&Goal>)`, `same_revision`, monotonic `next_updated_at`, inbox `pending` guard, `goal_round` ignoring `reminder: true`, overflow marker `${id}:${updatedAt}`, and `session.inbox.cancelled` / `session.revert.committed` cleanup | `crates/oc-core/src/goal.rs`, `crates/oc-core/src/goal/judge.rs`, `crates/oc-core/src/goal/lifecycle.rs`, `crates/oc-core/src/goal/tests.rs` |
| OpenAI fallback catalog | Add `gpt-6.3-astra` and `gpt-6.3-astra-fast` to `FALLBACK_MODELS` | `crates/oc-ai/src/catalog/openai.rs` |

## Verified Checks (`2026-12-18`, Fedora Linux)

- `git ls-remote --tags --refs https://github.com/anomalyco/opencode.git`: latest tag confirmed as `v2.6.3` (`af61279cc079a90a911258eea4d20790a4ad2ac7`).
- `cargo check --workspace`: passed.
- `node scripts/parity-inventory.mjs`: passed (`217` ops, `216/216` engine methods, `0` stubs).
- `python3 crates/oc-server/codegen/gen.py --check`: passed (`generated.rs` up to date).
- `node scripts/differential/run.mjs --selftest`: passed.
- `CARGO_BUILD_JOBS=1 cargo test -p oc-core --lib`: **468 passed; 0 failed; 0 ignored**.
- `CARGO_BUILD_JOBS=1 cargo test -p oc-ai --lib`: **184 passed; 0 failed; 0 ignored** (includes `providers::proxy_gateways::tests` for Bifrost, Kong, and Portkey; Perplexity confirmed `@ai-sdk/perplexity`-only in upstream `packages/ai/src/`).
- `CARGO_BUILD_JOBS=1 cargo test -p oc-mcp --lib`: **59 passed; 0 failed; 0 ignored**.
- `CARGO_BUILD_JOBS=1 cargo test -p oc-tui --lib`: **706 passed; 0 failed; 5 ignored** (fixed `keymap::tests::format` canonical modifier ordering `alt+super+]` / `alt+super+[`).
- `CARGO_BUILD_JOBS=1 cargo test -p oc-util --lib`: **93 passed; 0 failed; 1 ignored**.
- `CARGO_BUILD_JOBS=1 cargo test -p oc-schema --lib`: **10 passed; 0 failed; 0 ignored**.
- `CARGO_BUILD_JOBS=1 cargo test -p oc-config --lib`: **134 passed; 0 failed; 0 ignored**.
- `CARGO_BUILD_JOBS=1 cargo test -p oc-git --lib`: **36 passed; 0 failed; 0 ignored**.
- `CARGO_BUILD_JOBS=1 cargo test -p oc-storage --lib`: **12 passed; 0 failed; 0 ignored**.
- `CARGO_BUILD_JOBS=1 cargo test -p oc-tools --lib`: **347 passed** prior + **1 fixed** (`websearch::tests::more2::service_registers_builtins_in_plugin_order`: **1 passed; 0 failed; 0 ignored**).
- `CARGO_BUILD_JOBS=1 cargo test -p oc-plugin --lib`: **20 passed; 0 failed; 0 ignored**.
- `CARGO_BUILD_JOBS=1 cargo test -p oc-persistent-pty --lib`: **31 passed; 0 failed; 0 ignored**.
- `CARGO_BUILD_JOBS=1 cargo test -p oc-tunnel --lib`: **39 passed; 0 failed; 0 ignored**.
- `CARGO_BUILD_JOBS=1 cargo test -p oc-codemode --lib`: **61 passed; 0 failed; 0 ignored**.
- `CARGO_BUILD_JOBS=1 cargo test -p oc-server --lib`: **75 passed; 0 failed; 0 ignored**.
- `CARGO_BUILD_JOBS=1 cargo test -p oc-backend --lib`: **54 passed; 0 failed; 0 ignored**.
- `CARGO_BUILD_JOBS=1 cargo test -p oc-core --lib integrations::tests`: **4 passed; 0 failed; 0 ignored** (`register_bifrost` & `register_portkey` added in `integrations.rs`).
- `opencode-rs --bin opencode-rs` unit tests: **114 passed; 0 failed; 0 ignored** (`0.25s`).
- `opencode-rs` integration tests (7 suites, `machine_update.rs` mock version bumped to `2.6.3`): **31 passed; 0 failed; 0 ignored**.
- `CARGO_BUILD_JOBS=1 cargo clippy -p <crate> --all-targets --no-deps -- -D warnings`: **17/17 workspace crates passed with 0 warnings / 0 errors**.
- Live differential suite (`node scripts/differential/run.mjs` against `/home/fefora/oc-ref-263`): **249/249 verified passing** (initial full run `237/249`; persistent-PTY rerun `10/10` with `OPENCODE_PTY_BIN`; `credential-create,model-list` rerun `2/2` on rebuilt `19:51` binary; `zz-oauth-gitlab-complete` rerun `1/1` in isolated loopback via `unshare -rn` without touching `moonlight-web-stream`).

## Out of Scope

- Rune Desktop / Web UI (Electron/SolidJS/Wasm browser UI, Psychoscript GUI plugins, built-in browser engine, window chrome, Hex dictation).
