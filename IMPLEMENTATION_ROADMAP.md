# OpenCode Rust (`opencode-rs`) — Implementation Roadmap

Baseline: Official OpenCode `v2.6.0` (commit `9399e28ed575268f8fedd04d790b7c32c0352b54`).
See [`PARITY_AUDIT.md`](./PARITY_AUDIT.md) for detailed file-level evidence and verification status.

## Completed

- [x] **Priority 0 — Repository Validation**: Removed stale `crates/ocd/` pycache; explicit 17-member Cargo workspace (`05cb7cc`).
- [x] **Priority 1 — Four Outstanding API Operations**: Implemented `experimental_session_asset`, `experimental_automation_update`, `experimental_generate_speech`, and `experimental_generate_transcription` with SQLite migrations (`b2ba211`). 217/217 OpenAPI operations, 216/216 backend engine methods, 0 gaps.
- [x] **Priority 2 (Harness & Corpus) — Differential Infrastructure**: Bumped workspace to `2.6.0`, updated `scripts/differential/run.mjs` and `.github/workflows/differential.yml` to `v2.6.0`, expanded corpus to 249 cases (`823830f`).
- [x] **Priority 3 — Code Mode Parity**: Erasable TypeScript annotation stripping, `ArrayBuffer`/TypedArray boundary diagnostics, `sessionID` global binding, direct tools callable in Code Mode, per-session `globalThis` isolation (`46add17`).
- [x] **Priority 4 — MCP Parity**: Transient resource-read retries (`c334924`), default-on `mcp_skills` (`server:skill`), untruncated tool descriptions, HTTP 404 session reconnect + retry, connection pooling, MCP Apps.
- [x] **Priority 5 — Video & Media Parity**: Meta Muse Video 2 (`meta/videos`), xAI video cancellation (`DELETE /videos/{id}`), live polling progress persistence, durable job recovery & cancellation (`6256e92`).
- [x] **Priority 6 — Security & Reliability Parity**: Cross-origin credentialed media redirect header stripping, account-switch provider state drop, git snapshot `tooBroad` guard (`$HOME`/`/`/data), automation leader lease guard when disabled (`6256e92`).
- [x] **Priority 7 — TUI Parity**: Running `codemode`/`image`/`video` jobs in footer & composer with `ctrl+d` cancellation, prompt cache hit rate percentage in turn usage, direct-child subagent spend.
- [x] **Priority 8 & 9 — Release Audit & Meaningful Parity Checks**: Created `PARITY_AUDIT.md` and hardened `scripts/parity-inventory.mjs` to detect unimplemented stubs and verify `PARITY_AUDIT.md` coverage.

## Remaining

- [ ] Implement `opencode.session.create` in `crates/oc-tools/src/tools/opencode.rs` for full Code Mode namespace parity (`session-context-raw` / `session-context-usage`).
- [ ] Re-run `zz-oauth-gitlab-complete` when port `8080` is free, and re-run `model-list` / `session-context-raw` against a matching `oc-ref-263` binary once available.
- [ ] Run modified-crate unit tests (`oc-ai`, `oc-tools`, `oc-codemode`, `oc-core`) and Fedora `-j 4` release build on the latest binary.
- [ ] Native Rust provider adapters for Portkey, Bifrost, and Perplexity (Kong AI Gateway registration added in `crates/oc-core/src/integrations.rs`; others usable via OpenAI-compatible baseURL / `@ai-sdk/perplexity` bridge).
- [ ] Add `gpt-6.3-astra` ID to bundled OpenAI catalog snapshot when refreshing upstream `models.dev` data.

## Blocked

- [ ] Windows native build verification.

## Out of Scope

- Official Rune Desktop / Web UI components (this repository is the Rust CLI, TUI, and HTTP server port).
