# OpenCode v2.6.0 Implementation Roadmap (`opencode-rs`)

- **Upstream reference:** `https://github.com/anomalyco/opencode.git` tag `v2.6.0` (`9399e28ed575268f8fedd04d790b7c32c0352b54`)
- **Baseline:** `opencode-rs` v2.5.1 (Mac repo `~/Documents/GitHub/opencode-rust` HEAD `de084261d8534e884659991bb3c509cbc7df4c7a`, Fedora working tree `/home/fefora/oc-port`)
- **Updated:** 2026-12-17

## Batch 1 — Config, Defaults, Flags, Claude Context Caps & Perplexity Web Search
1. `crates/oc-config/src/fold.rs`: Raise default `experimental.subagent_depth` from `1` to `2` (matching `packages/core/src/session/subagent-depth.ts`).
2. `crates/oc-config/src/flag.rs` & `schema/experimental.rs`: Sync registry to v2.6.0:
   - Enable `mcp_skills`, `litellm`, and `identities` by default (remove retired experimental flag gates from `oc-core`).
   - Add `session_asset`, `codemode_wait` (opt-in), `subagent_join`, `codemode_shell_timeout`, `idle_compaction` (opt-in), `portkey`, `bifrost`, `identity_status`, `no_project`, `sidebar_multi_select`.
   - Remove `opencode_api` from `OPT_IN_ONLY` (keep in `LOCAL_ONLY`).
3. `opencode.provider.claude-context-caps`: Port from `packages/core/src/plugin/provider/claude-context-caps.ts` (`432_000` cap when `model.family.starts_with("claude")` and `input_window > 432_000`).
4. `crates/oc-tools/src/websearch/perplexity.rs`: Port Perplexity web search provider from `packages/core/src/plugin/websearch/perplexity.ts`.

## Batch 2 — Automations & OpenAPI v2.6.0 (`212 → 217`)
1. `crates/oc-core/src/automation/code.rs`: Replace hardcoded `TIMEOUT_MS = 30_000` default cap with optional `timeout`.
2. Update `assets/openapi.json` from `oc-ref-260/packages/protocol/openapi.json` and run `python3 crates/oc-server/codegen/gen.py`.
3. Implement the 5 new operations:
   - `PATCH /api/experimental/automation/{automationID}` (`experimental.automation.update`)
   - `POST /api/experimental/generate/speech` (`experimental.generate.speech`)
   - `POST /api/experimental/generate/transcription` (`experimental.generate.transcription`)
   - `GET /api/experimental/session/{sessionID}/asset` (`experimental.session.asset`)
   - `POST /api/experimental/location/scratch` (`experimental.location.scratch`)

## Batch 3 — Image/Video, Code Mode, MCP, Security & TUI
1. Image/Video: up to 16 reference images, save every returned image, matching MIME extensions, xAI video cancellation + live progress, Meta Muse Video 2.
2. Security: strip custom headers on cross-origin credentialed media redirects, drop provider-specific state on account switch, skip git snapshot on `$HOME`/`/`/data dir, skip automation leader lease when `automations: false`.
3. Code Mode: TypeScript annotation stripping, `ArrayBuffer`/typed arrays, `sessionID`, direct tools callable.
4. MCP: resource read retry (×2), stop 2048-char truncation, 404 reconnect.
5. TUI: live image/video job progress + `ctrl+d` cancel, cache hit rate & subagent spend, remote `--server` tab isolation.

## Verification Gates
- `cargo fmt --all -- --check`
- `cargo clippy --locked --workspace --all-targets -- -D warnings`
- `python3 crates/oc-server/codegen/gen.py --check`
- `node scripts/parity-inventory.mjs`
- `node scripts/differential/run.mjs --selftest`
- `cargo test --locked --workspace` (with `CARGO_BUILD_JOBS=2`)
- Sync verified changes back to Mac `~/Documents/GitHub/opencode-rust` and commit cleanly.
