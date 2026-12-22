# OpenCode Rust v2.6.3 — Phase 3.5 Final Acceptance Report

- **Date**: `2026-12-22`
- **Canonical Mac Repository**: `/Users/mohaksinghal/Documents/GitHub/opencode-rust` (`main`, HEAD `16d6d05` + local parity fixes)
- **Fedora Linux Environment**: `/home/fefora/oc-port` (synced via `ssh fedora-ts`, `Linux fedora 7.3.9-300.fc45.x86_64`)
- **Pinned Upstream Target**: `https://github.com/anomalyco/opencode` tag `v2.6.3` (`af61279cc079a90a911258eea4d20790a4ad2ac7`)
- **Application Release Target**: `2.6.3-rs.3` (no new release published in this parity session)

## 1. Binary & CI Verification

| Platform | Evidence | SHA-256 / Run ID | Result |
| --- | --- | --- | --- |
| Fedora Linux x86_64 | `/home/fefora/oc-port/target/debug/opencode-rs` (`CARGO_BUILD_JOBS=1 CARGO_INCREMENTAL=0`) | `1f487ba5ab2160536bdbc182871572db285bd1aa626f2a7f22aeb9e5748de992` | **BUILD_OK** |
| Windows x86_64 (GitHub Actions) | `Windows x86_64 CI` (`release-dryrun-v2.6.3-rs.4-51001978475`) | Run `51002191548` | **PASS** |
| Windows x86_64 (GitHub Actions) | `Windows x86_64 CI` (`windows-release-ci`, `f071795`) | Run `50993654333` | **PASS** |
| Main CI (GitHub Actions) | `CI` (`main`) | Run `51001899006` | **PASS** |
| macOS ARM64 | Baseline checks (`parity-inventory.mjs`, `gen.py --check`, `run.mjs --selftest`, `rustfmt --edition 2024 --check`) | No local Rust build run (offloaded to `fedora-ts`) | **PASS** |

## 2. API, Codegen & Static Checks

- `node scripts/parity-inventory.mjs`: **PASS** (`217 operations, 216/216 engine methods implemented (0 stubs), 0 documented gaps, PARITY_AUDIT.md verified`)
- `python3 crates/oc-server/codegen/gen.py --check`: **PASS** (`generated file is up to date`)
- `node scripts/differential/run.mjs --selftest`: **PASS** (`differential selftest passed`)
- Production `todo!()` / `unimplemented!()` scan across `crates/`: **0 matches**
- CLI `--help` comparison (Fedora): exact match across all **18 subcommands**, **6 flags**, and **6 global flags**

## 3. Parity Fixes Applied in This Session

1. **`crates/oc-ai/src/catalog/openai.rs` (`OpenAiPlugin::models`)**: Fixed a live differential mismatch on `model-default` and `model-list` (`$.data.variants` / `$.data[0].variants`: upstream 6 vs port 5, missing `persistent`). Upstream `packages/core/src/plugin/provider/openai.ts:425` adds the `persistent` variant (`reasoningEffort: "disabled"`, `reasoningSummary: "auto"`, `include: ["reasoning.encrypted_content"]`) to `gpt-6.3-astra` before the ChatGPT-plan early return.
2. **`crates/oc-ai/src/transcription.rs` (`#[cfg(test)] mod tests`)**: Added 5 unit tests covering `decode_transcript` (valid payload + missing text error), `TranscriptionModel::openai` defaults, empty audio rejection, and Google word-timestamp rejection.

## 4. Live Differential Suite (249 Cases, Fedora vs `/home/fefora/oc-ref-263`)

- **Run 1 (pre-fix `16d6d05`)**: `246 PASS / 3 FAIL / 0 SKIP`
  - `FAIL model-default`: missing `persistent` variant on `gpt-6.3-astra`
  - `FAIL model-list`: missing `persistent` variant on `gpt-6.3-astra`
  - `FAIL zz-oauth-gitlab-complete`: environmental (`127.0.0.1:8080` occupied by host `python3` pid `1086`)
- **Run 2 (post-fix `sha256: 1f487ba5ab2160536bdbc182871572db285bd1aa626f2a7f22aeb9e5748de992`)**: **`248 PASS / 1 FAIL / 0 SKIP`**
  - `PASS model-default`
  - `PASS model-list`
  - Only remaining failure: `zz-oauth-gitlab-complete` (environmental port `8080` conflict on Fedora host — host process not killed)

## 5. Specialized Audits & Live Verification

| Area | Status | Evidence / Notes |
| --- | --- | --- |
| Live Interactive PTY TUI (Fedora) | **PARTIAL** | Side-by-side PTY probe (`120×40` -> `80×24` -> `160×50`, Unicode input, shutdown). Upstream: `boot_ok=True boot_s=0.81 initial_bytes=14549 dsr=2 resize_80x24=6093 resize_160x50=13238 input_echo=130 rc=0 visible_chars=15131`. Rust `mini --standalone`: `boot_ok=True boot_s=3.01 initial_bytes=10686 dsr=1 resize_80x24=1774 resize_160x50=2405 input_echo=1608 rc=143 visible_chars=6766`. Note: double `Ctrl+C` exits upstream with `rc=0`, while Rust `mini` remained alive until `SIGTERM` (`rc=143`). |
| LSP (`v2.6.3` source audit) | **VERIFIED (matches upstream)** | Upstream `v2.6.3` (`af61279`) contains no live LSP client or `rust-analyzer` runner — only `packages/schema/src/config/lsp.ts` and `packages/schema/src/lsp-event.ts` (`lsp.updated`). Rust matches both in `crates/oc-config/src/schema/lsp.rs`, `crates/oc-server/src/generated.rs`, and `crates/oc-server/src/sse.rs`. |
| Speech & Transcription (`oc-ai`) | **PASS (unit) / NOT TESTED (live paid APIs)** | Upstream `v2.6.3` wired speech providers: `openai`, `openai-compatible`, `opencode`, `xai`, `google`, `google-vertex` — all matched by Rust `SpeechProtocol::{OpenAI, Xai, Google}`. Wired transcription providers: `openai`, `openai-compatible`, `opencode`, `deepgram`, `google`, `google-vertex` — all matched by Rust `TranscriptionProtocol::{OpenAI, Deepgram, Google}`. Fedora tests: `transcription::tests` **5 passed, 0 failed**; `speech::tests` **3 passed, 0 failed**. |
| Update / `upgrade --check` (isolated temp HOME) | **PASS** | Detected `2.6.3-rs.3` (`tag v2.6.3-rs.3`, `channel stable`), reported `signature asset present, pinned release key not configured in this build`, and correctly flagged `Installation: local/source build (not auto-updatable)` with exit code `0`. |
| `@opencode/codemode` Bun worker | **PARTIAL (version pin)** | `crates/oc-codemode/bun-worker/package.json` pins `@opencode/codemode` `2.5.1` vs upstream `v2.6.3`. |

## 6. Final Verdict

**PARTIAL (248/249 live differential pass; 0 code defects remaining in corpus).** All applicable API routes (`216/216`, `0` stubs), CLI subcommands/flags (`18` subcommands), wired speech/transcription providers, LSP schema/events, and Windows/main CI checks pass. Remaining items preventing an unqualified `100% VERIFIED` verdict are:
1. `zz-oauth-gitlab-complete` could not execute on Fedora due to host port `8080` occupied by `python3` pid `1086`.
2. Double `Ctrl+C` exit difference in `opencode-rs mini --standalone` (`rc=143` via `SIGTERM` vs upstream `rc=0`).
3. Full multi-screen interactive TUI keystroke matrix (beyond boot/DSR/resize/Unicode/shutdown) not yet automated.
4. Live paid-provider multimodal speech/transcription calls not run.
5. `@opencode/codemode` Bun worker remains pinned at `2.5.1`.
6. Remote Windows SSH host `a@10.195.24.144` was unreachable (Windows verified via GitHub Actions CI instead).
