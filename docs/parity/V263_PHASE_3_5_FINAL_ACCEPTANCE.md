# OpenCode Rust v2.6.3 — Phase 3.5 Final Acceptance Report (Fedora Only)

- **Date**: `2026-12-22`
- **Canonical Mac Repository**: `/Users/mohaksinghal/Documents/GitHub/opencode-rust` (`main`, commit `616d1df`)
- **Fedora Linux Environment**: `/home/fefora/oc-port` (`ssh fedora-ts`, `Linux fedora 7.3.9-300.fc45.x86_64`)
- **Pinned Upstream Target**: `https://github.com/anomalyco/opencode` tag `v2.6.3` (`af61279cc079a90a911258eea4d20790a4ad2ac7`)
- **Scope**: Fedora Linux only. Windows testing and release publication are explicitly excluded.

## 1. Binary & Baseline Checks

- **Fedora Debug Binary**: `/home/fefora/oc-port/target/debug/opencode-rs` (`sha256: 1f487ba5ab2160536bdbc182871572db285bd1aa626f2a7f22aeb9e5748de992`)
- **API & Codegen**: `217` ops, `216/216` engine methods implemented (`0` stubs), `0` documented gaps, `gen.py --check` passed
- **Production stub scan**: `0` `todo!()` / `unimplemented!()` in production code across `crates/`
- **CLI `--help` parity**: exact match across all **18 subcommands**, **6 flags**, and **6 global flags**

## 2. Differential Corpus (`unshare -r -n`, 3 Consecutive Runs)

- **Run 1**: `249 PASS / 0 FAIL / 0 SKIP` (`rc=0`, `14:09:03`–`14:10:24 IST`)
- **Run 2**: `249 PASS / 0 FAIL / 0 SKIP` (`rc=0`, `14:10:24`–`14:11:46 IST`)
- **Run 3**: `249 PASS / 0 FAIL / 0 SKIP` (`rc=0`, `14:11:46`–`14:13:12 IST`)
- **Total**: **`747 / 747 PASS` (`0` failed, `0` skipped, `0` flaky)**
- Host port `127.0.0.1:8080` (`python3` pid `1086`) remained completely untouched.

## 3. Parity Fixes & Verification Summary

| Area | Status | Evidence |
| --- | --- | --- |
| `gpt-6.3-astra` `persistent` variant (`crates/oc-ai/src/catalog/openai.rs`) | **VERIFIED** | Fixed `model-default` & `model-list` differential mismatches in `616d1df`; matches upstream `packages/core/src/plugin/provider/openai.ts:425` |
| Double `Ctrl+C` shutdown (`opencode-rs mini --standalone`) | **VERIFIED** | Empty prompt: natural exit `rc=0` (`2.69s`); typed then cleared: natural exit `rc=0` (`2.17s`); upstream typed-cleared: `rc=0` (`0.67s`). No code defect — earlier probe stopped after clearing + arming without waiting. |
| Interactive PTY TUI Matrix (Fedora, `120×40` → `80×24` → `160×50`) | **VERIFIED (mini core flows)** | Boot, DSR handshake, `Ctrl+C` clear, `/` slash menu, `Ctrl+P` menu dialog, `SIGWINCH` resizes, exit prompt, and double `Ctrl+C` exit (`rc=0`) all match upstream `v2.6.3`. |
| Bun Code Mode (`oc-codemode`) | **VERIFIED (API/tests)** | `oc-codemode --lib`: **61 passed, 0 failed** (`0.04s`). `worker.ts` imports `{ CodeMode, Extension, Namespace, Tool }`, matching upstream `packages/codemode/src/index.ts`. `package.json` pins `@opencode/codemode` `2.5.1` (upstream `2.6.3`). |
| Speech & Transcription (`oc-ai`) | **PASS (unit) / UNVERIFIED (live paid APIs)** | `transcription::tests` **5/5 passed** (`616d1df`); `speech::tests` **3/3 passed**. All upstream-wired providers (`openai`, `openai-compatible`, `opencode`, `xai`, `google`, `google-vertex`, `deepgram`) implemented. Live paid-provider calls not executed. |
| LSP (`v2.6.3` source audit) | **VERIFIED** | Upstream `v2.6.3` contains no live LSP client / `rust-analyzer` runner — only `config/lsp.ts` and `lsp-event.ts` (`lsp.updated`), both matched in Rust. |
| Updater & Security (`opencode-rs`) | **VERIFIED (isolated)** | `release::security_tests` **6/6 passed**; `commands::upgrade::tests` **5/5 passed**; isolated `upgrade --check` exited `0` and refused auto-update on local/source build. |

## 4. Final Verdict

**PARTIAL (deterministic & differential parity complete: `747/747` across 3 consecutive runs, `216/216` API methods, `0` stubs, `0` code defects).** Live paid-provider speech/transcription API calls and full multi-screen interactive TUI workflows (e.g. live model-backed permission prompts, long transcript scrolling, theme switching) remain unverified in this Fedora-only run; `@opencode/codemode` remains pinned at `2.5.1` in `crates/oc-codemode/bun-worker/package.json`.
