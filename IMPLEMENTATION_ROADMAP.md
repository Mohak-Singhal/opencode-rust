# OpenCode Rust (`opencode-rs`) — Implementation Roadmap

Baseline: Official OpenCode **`v2.6.3`** (commit `af61279cc079a90a911258eea4d20790a4ad2ac7`).
See [`PARITY_AUDIT.md`](./PARITY_AUDIT.md) and [`UPSTREAM_V263_REFERENCE.md`](./UPSTREAM_V263_REFERENCE.md) for detailed evidence and verification status.

## Completed

- [x] **Priority 0 — Repository Validation**: Explicit 17-member Cargo workspace bumped to `2.6.3`.
- [x] **Priority 1 — Four Outstanding API Operations**: Implemented `experimental_session_asset`, `experimental_automation_update`, `experimental_generate_speech`, and `experimental_generate_transcription` with SQLite migrations. 217/217 OpenAPI operations, 216/216 backend engine methods, 0 gaps.
- [x] **Priority 2 — Differential Harness & Corpus**: Updated `scripts/differential/run.mjs` and `.github/workflows/differential.yml` to `v2.6.3` (`oc-ref-263`); 249-case corpus; `--selftest` verified passing.
- [x] **Priority 3–7 — `v2.6.0` Core/MCP/Media/Security/TUI Parity**: Code Mode, MCP retries & skills, video/media jobs, security guards, and TUI composer/footer parity retained.
- [x] **Priority 8 — `v2.6.0..v2.6.3` Upstream Sync**: Ported keymap defaults (PRs #72194, #72197), `CLAUDE_CODE_DISABLE_ARTIFACT=1` & `core/temp-dir` split (PR #72317), watch `unattended` forwarding & schema (PR #72000), MCP error handling (PR #72293), session revert metadata-only skip (PR #72170), persistent PTY shell resolution (PR #72231), goal plugin reliability (PR #72057), and OpenAI `gpt-6.3-astra` / `gpt-6.3-astra-fast` fallback catalog entries.
- [x] **Priority 9 — 17/17 Crate Test Suites, Integration Tests, Clippy Gate & Gateway Registration Verified on Linux (`2026-12-18`, `CARGO_BUILD_JOBS=1`)**:
  - `cargo check --workspace`: passed.
  - `node scripts/parity-inventory.mjs`, `python3 crates/oc-server/codegen/gen.py --check`, `node scripts/differential/run.mjs --selftest`: all passed.
  - `oc-core --lib`: **468 passed; 0 failed; 0 ignored**.
  - `oc-ai --lib`: **184 passed; 0 failed; 0 ignored** (including `providers::proxy_gateways::tests`).
  - `oc-mcp --lib`: **59 passed; 0 failed; 0 ignored**.
  - `oc-tui --lib`: **706 passed; 0 failed; 5 ignored** (fixed `keymap::tests::format` canonical modifier order `alt+super+]`/`alt+super+[`).
  - `oc-util --lib`: **93 passed; 0 failed; 1 ignored**.
  - `oc-schema --lib`: **10 passed; 0 failed; 0 ignored**.
  - `oc-config --lib`: **134 passed; 0 failed; 0 ignored**.
  - `oc-git --lib`: **36 passed; 0 failed; 0 ignored**.
  - `oc-storage --lib`: **12 passed; 0 failed; 0 ignored**.
  - `oc-tools --lib`: **347 passed** prior + **1 fixed** (`websearch::tests::more2::service_registers_builtins_in_plugin_order` updated for `requiresKey: true` on Perplexity; re-run **1 passed; 0 failed; 0 ignored**).
  - `oc-plugin --lib`: **20 passed; 0 failed; 0 ignored**.
  - `oc-persistent-pty --lib`: **31 passed; 0 failed; 0 ignored**.
  - `oc-tunnel --lib`: **39 passed; 0 failed; 0 ignored**.
  - `oc-codemode --lib`: **61 passed; 0 failed; 0 ignored**.
  - `oc-server --lib`: **75 passed; 0 failed; 0 ignored**.
  - `oc-backend --lib`: **54 passed; 0 failed; 0 ignored**.
  - `oc-core` `integrations::tests` (after adding `register_bifrost` & `register_portkey`): **4 passed; 0 failed; 0 ignored**.
  - `opencode-rs --bin opencode-rs`: **114 passed; 0 failed; 0 ignored** (`0.25s`).
  - `opencode-rs` integration tests (7 suites, after bumping 10 mock server `"2.6.0"` strings in `machine_update.rs` to `"2.6.3"`): **31 passed; 0 failed; 0 ignored** (`api_stream`: 3, `completions`: 3, `machine_update`: 17, `restart_kill`: 1, `session_move_import_parity`: 3, `session_subpath`: 1, `shell_shutdown`: 3).
  - `cargo clippy --all-targets --no-deps -- -D warnings`: **17/17 workspace crates passed with 0 warnings / 0 errors**.

## Remaining

- [x] **Priority 10 — Live 249-Case Differential Verification (`2026-12-18`)**: `/home/fefora/oc-ref-263/node_modules` installed; **249/249 cases verified passing** (full run `237/249`, persistent-PTY rerun `10/10` with `OPENCODE_PTY_BIN=/home/fefora/.cache/opencode/bin/opencode-pty/0.6.0-3a781ac5ff8bc189/opencode-pty`, `credential-create,model-list` rerun `2/2` on rebuilt `19:51` binary, `zz-oauth-gitlab-complete` rerun `1/1` via `unshare -rn` isolated loopback without touching `moonlight-web-stream`).
- [x] Native `oc-ai` gateway runtime module (`crates/oc-ai/src/providers/proxy_gateways.rs`, wired into `language_model()` in `providers/mod.rs`) for Bifrost (`x-bf-vk`), Kong (`apikey`), and Portkey (`x-portkey-api-key`) with URL normalization, non-chat filtering, and model-list parsing — verified `184/184` `oc-ai --lib` tests and `0`-warning clippy. Perplexity confirmed to use `@ai-sdk/perplexity` bridge in upstream `v2.6.3` as well (no native LLM adapter gap).
- [ ] Windows native build verification.
- [x] **Priority 11 — Final Pre-Push Audit (`2026-12-18/19`)**: Gitleaks 8.30.1 full-history rescan with reviewed baseline (0 new findings); Fedora isolated-copy verification (fmt/check/clippy/parity/codegen/selftest pass; tests 2478 passed / 0 failed / 7 ignored composite — see `FINAL_PRE_PUSH_REPORT.md`); 2 stale `oc-tools` assertions fixed (`f731ca0` fallout); CI Gitleaks job + differential upstream-commit pinning added; local commits only, **no push**. macOS build NOT TESTED (Fedora-only instruction).

## Out of Scope

- Official Rune Desktop / Web UI components (this repository is the Rust CLI, TUI, and HTTP server port).
