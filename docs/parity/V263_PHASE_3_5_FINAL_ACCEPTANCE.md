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
| Bun Code Mode (`oc-codemode`) | **VERIFIED** | Aligned `crates/oc-codemode/bun-worker/package.json` & `bun.lock` from `@opencode/codemode@2.5.1` to **`2.6.3`** (`psychoscript 0.20.0`, `effect 4.1.0`, `acorn 8.15.0`). `bun install` succeeded, all 4 exports (`CodeMode`, `Extension`, `Namespace`, `Tool`) verified, `worker.ts` transpiled cleanly (`6ms`), and `oc-codemode --lib` passed **61/61** (`0.05s`). |
| Speech & Transcription (`oc-ai`) | **PASS (deterministic HTTP) / UNVERIFIED (live paid APIs)** | Deterministic loopback HTTP fixture tests added and passed on Fedora: `speech::tests` **6/6** (`0.11s`) covering OpenAI Bearer + binary audio, Google inlineData base64, and HTTP 401 error propagation; `transcription::tests` **8/8** (`0.00s`) covering OpenAI multipart + decode, Deepgram query + words/utterances, and Google candidate text decode. Live paid-provider calls not executed. |
| TUI `/update` tests (`oc-tui`) | **VERIFIED** | `/tmp/oc-phase58.log`: `oc-tui --lib update_tests` **5/5 passed** (`4.49s`) covering missing updater, background notice + skip, check/install/restart offer, current/unavailable/failure states, and auto-install restart message. |
| LSP (`v2.6.3` source audit) | **VERIFIED** | Upstream `v2.6.3` contains no live LSP client / `rust-analyzer` runner — only `config/lsp.ts` and `lsp-event.ts` (`lsp.updated`), both matched in Rust. |
| Updater & Security (`opencode-rs`) | **VERIFIED (isolated)** | `release::security_tests` **6/6 passed**; `commands::upgrade::tests` **5/5 passed**; isolated `upgrade --check` exited `0` and refused auto-update on local/source build. |

## 4. Final Verdict

**FUNCTIONAL PARITY VERIFIED, EXTERNAL VALIDATION PENDING.** All deterministic protocol, CLI, API (`216/216`, `0` stubs), differential (`747/747` across 3 consecutive runs in `unshare -r -n`), Bun Code Mode (`@opencode/codemode@2.6.3`, `61/61`), TUI update (`5/5`), core interactive PTY matrix (including double `Ctrl+C` `rc=0`), and updater security (`6/6`, `5/5`) checks pass on Fedora. Because live paid-provider speech/transcription API calls and live model-backed multi-screen TUI flows were not executed, this report does not claim unqualified `100% VERIFIED`.
