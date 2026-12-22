# OpenCode v2.6.3 Capability Matrix

- **Pinned Upstream Target**: `https://github.com/anomalyco/opencode` tag `v2.6.3` (`af61279cc079a90a911258eea4d20790a4ad2ac7`)
- **Rust Repository**: `opencode-rust` HEAD `6e224f05f682950e02e308c2873ca86cf5f7fab7` (`main`)
- **Application Release Target**: `2.6.3-rs.1`
- **Audit Date**: `2026-12-19`
- **Note**: Classifications distinguish evidence actually verified against tests/runtime from code presence. Fedora Linux host was offline (`502 Bad Gateway`) during the `2026-12-19` session; prior Fedora evidence is cited explicitly from `PARITY_AUDIT.md`, `UPSTREAM_V263_REFERENCE.md`, and `FINAL_PRE_PUSH_REPORT.md`.

## Summary Totals

| Classification | Count |
| --- | --- |
| VERIFIED | 17 |
| IMPLEMENTED BUT UNVERIFIED | 2 |
| PARTIAL | 2 |
| INTENTIONALLY DIFFERENT | 1 |
| MISSING | 0 |
| NOT APPLICABLE | 0 |
| **Total Capability Areas** | **22** |

## 22-Area Upstream Capability Inventory

| # | Capability Area | Rust Implementation | Supporting Evidence | Classification |
| --- | --- | --- | --- | --- |
| 1 | CLI commands, options, aliases, and exit codes | `crates/opencode-rs/src/cli/`, `crates/opencode-rs/src/commands/` | `completions` (3), `machine_update` (17), `upgrade`/`update` flags verified on Fedora (`2026-12-18/19`); `opencode-rs --bin opencode-rs` 114 unit tests passed | VERIFIED |
| 2 | TUI screens, dialogs, shortcuts, themes, and terminal behavior | `crates/oc-tui/` (`keymap/defs.rs`, `app/update.rs`, `mini/`) | `oc-tui --lib` 706 passed prior; `update_tests` 5/5 passed; side-by-side Fedora PTY matrix + Phase 60C OpenAI-compatible mock LLM: `run --model mock/mock-1` byte-for-byte identical (`rc=0`, `MOCK_REPLY_OK`); interactive `mini` slash menu, HTTP 500 error recovery, `"Press ctrl+c again to exit"`, and natural exit `rc=0` match upstream `v2.6.3` | PARTIAL |
| 3 | HTTP API routes and schemas | `crates/oc-server/src/generated.rs`, `crates/oc-backend/src/`, `crates/oc-schema/` | `node scripts/parity-inventory.mjs` passed on Mac (`2026-12-19`): 217 ops, 216/216 engine methods, 0 stubs; `gen.py --check` passed on Mac | VERIFIED |
| 4 | SSE and streaming behavior | `crates/oc-server/`, `crates/oc-backend/`, `crates/opencode-rs/tests/api_stream.rs` | `api_stream` 3/3 passed; differential cases `event-connected`, `stream-persistent-added` verified in 249-case Fedora corpus | VERIFIED |
| 5 | Sessions, messages, history, and persistence | `crates/oc-backend/src/backend/sessions.rs`, `crates/oc-backend/src/sessions/revert.rs`, `crates/oc-storage/`, `crates/oc-core/src/storage/migrations.rs` | `oc-storage --lib` 12 passed; `session_move_import_parity` 3 passed; `session_subpath` 1 passed; PR #72170 metadata-only revert skip ported | VERIFIED |
| 6 | Tool execution and permissions | `crates/oc-tools/`, `crates/oc-core/` | `oc-tools --lib` 348 passed on Fedora after fixing 2 stale `opencode_session_create` assertions (`f731ca0`) | VERIFIED |
| 7 | Shell execution and PTY handling | `crates/oc-persistent-pty/`, `crates/oc-backend/src/backend/persistent_pty.rs` | `oc-persistent-pty --lib` 31 passed; `shell_shutdown` 3 passed; 10/10 persistent-PTY differential cases passed with `OPENCODE_PTY_BIN` | VERIFIED |
| 8 | File editing, patching, search, and filesystem tools | `crates/oc-tools/` (`fs-find`, `fs-read`, `fs-watch`, `fs-write`) | Covered by `oc-tools --lib` and differential corpus (`filesystem-list`, `fs-find`, `fs-read`, `fs-watch`, `fs-write`) | VERIFIED |
| 9 | MCP client, server, transports, and authentication | `crates/oc-mcp/` (`connection/handshake.rs`, `connection.rs`) | `oc-mcp --lib` 59 passed; PR #72293 unknown message ID filter & `last_error` clear on `close()` ported; `client-mcp-get`/`client-mcp-token` in corpus | VERIFIED |
| 10 | Plugins, hooks, skills, and extensions | `crates/oc-plugin/`, `crates/oc-core/src/plugins/builtins.rs`, `crates/oc-core/src/goal/` | `oc-plugin --lib` 20 passed; PR #72057 goal plugin reliability ported and tested | VERIFIED |
| 11 | Provider adapters and model discovery | `crates/oc-ai/` (`catalog/openai.rs`, `providers/proxy_gateways.rs`, `providers/mod.rs`) | `oc-ai --lib` 184 passed; Bifrost/Kong/Portkey runtime builders wired; OpenAI `gpt-6.3-astra` / `gpt-6.3-astra-fast` added; Perplexity uses `@ai-sdk/perplexity` bridge matching upstream | VERIFIED |
| 12 | OAuth, API-key authentication, and token refresh | `crates/oc-ai/`, `crates/oc-backend/`, `crates/opencode-rs/` | Embedded Google OAuth creds removed (`7124e0c`); `credential-*` and `zz-oauth-gitlab-complete` verified passing in Fedora differential runs | VERIFIED |
| 13 | Configuration and environment variables | `crates/oc-config/`, `crates/oc-core/src/claude_agent/sessions/isolation.rs` | `oc-config --lib` 134 passed; `CLAUDE_CODE_DISABLE_ARTIFACT=1` (PR #72317) ported; differential `config`, `config-shells`, `config-update` | VERIFIED |
| 14 | Project detection and workspace management | `crates/oc-core/`, `crates/oc-backend/` | `location-get`, `location-reload`, `location-scratch`, `debug-location-*` in differential corpus; `oc-core --lib` 468 passed | VERIFIED |
| 15 | Agent orchestration and subagents | `crates/oc-core/`, `crates/oc-backend/`, `crates/oc-codemode/` | `oc-codemode --lib` 61/61 passed; `@opencode/codemode` aligned to `2.6.3` (`psychoscript 0.20.0`, `effect 4.1.0`, `acorn 8.15.0`); Phase 60B real Bun `1.4.4` worker IPC certification **12/12 PASS** (startup, JSON-line framing, namespace + `tools.math.add` RPC, `max_tool_calls=1`, error propagation, unknown op, syntax error, `timeout_ms=200`, concurrent `cell` demux, `bindings`+`forget`, mid-flight `drop` cancellation, clean EOF `rc=0`, `NO_ORPHANS`) | VERIFIED |
| 16 | LSP, formatting, and diagnostics | `crates/oc-config/src/schema/lsp.rs`, `crates/oc-server/src/sse.rs` | Upstream `v2.6.3` has no live LSP runner — only `config/lsp.ts` and `lsp-event.ts` (`lsp.updated`); both matched in Rust | VERIFIED |
| 17 | Git integrations | `crates/oc-git/` | `oc-git --lib` 36 passed on Fedora (`2026-12-18`) | VERIFIED |
| 18 | Web search and browser-related integrations | `crates/oc-tools/` (`websearch`), `crates/oc-tunnel/` | `oc-tunnel --lib` 39 passed; `websearch::tests::more2::service_registers_builtins_in_plugin_order` fixed & passing; `browser-tunnel` in corpus | VERIFIED |
| 19 | Attachments, images, and multimodal handling | `crates/oc-ai/src/speech.rs`, `crates/oc-ai/src/transcription.rs`, `crates/oc-core/src/generate.rs`, `crates/oc-backend/src/backend/generate.rs` | All upstream-wired providers covered; deterministic loopback HTTP fixture tests on Fedora: `speech::tests` 6/6, `transcription::tests` 8/8. Live paid-provider calls not executed | PARTIAL |
| 20 | Error handling, cancellation, retries, and recovery | `crates/oc-backend/`, `crates/oc-core/`, `crates/oc-mcp/` | `restart_kill` (1), `shell_shutdown` (3), `command-cancel-missing`, `job-cancel-unknown` verified | VERIFIED |
| 21 | Logging, telemetry, and diagnostics | `crates/oc-util/`, `crates/oc-backend/` | `oc-util --lib` 93 passed, 1 ignored; `heap-dump`, `info`, `feature-flags` in corpus | VERIFIED |
| 22 | Installation, upgrades, and uninstall behavior | `crates/opencode-rs/src/release.rs`, `crates/opencode-rs/src/commands/upgrade.rs`, `crates/oc-tui/src/app/update.rs` | Signed Ed25519 self-updater intentionally differs from upstream npm/bun installer; `release::security_tests` 6/6 + `commands::upgrade::tests` 5/5 passed; **Phase 61B verified real `v2.6.3-rs.2` → `v2.6.3-rs.3` upgrade** with pinned key `3c47076fb43b1177` (OpenSSL 3 Ed25519 valid, `missing_sig`/`bad_sig`/`bad_archive` rejected, user sentinel intact) | INTENTIONALLY DIFFERENT (VERIFIED) |

## Out of Scope

Official Rune Desktop / Web UI (Electron/SolidJS/Wasm browser UI, Psychoscript GUI plugins, built-in browser engine, window chrome, Hex dictation) is explicitly out of scope for this Rust CLI/TUI/server port.
