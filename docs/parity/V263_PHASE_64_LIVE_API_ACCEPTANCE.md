# OpenCode Rust v2.6.3 — Phase 64 Live API Acceptance & Billing Gate

**Date:** `2026-12-22`
**Environment:** Fedora (`ssh fedora-ts`, `Linux fedora 7.3.9-300.fc45.x86_64`) + Mac orchestrator
**Pinned Upstream:** `anomalyco/opencode` tag `v2.6.3` (`af61279cc079a90a911258eea4d20790a4ad2ac7`)
**Local Baseline:** `ba6e6d6` (PR `#7` open against `main`)
**Credentials Policy:** Zero credential values printed, logged, written to disk, or committed. On Fedora, `SIE_API_KEY`, `SUPERLINKED_API_KEY`, `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, `GOOGLE_API_KEY`, `DEEPGRAM_API_KEY`, and `XAI_API_KEY` are all `UNSET`.

## 1. Verdict

**BLOCKED — AWAITING EXPLICIT METERED-INFERENCE APPROVAL (`Phase 64C`)**

Per Phase 64C instructions, **no inference calls were made** to Superlinked Inference Engine (`SIE`) prior to explicit user approval of the proposed test plan, model IDs, endpoints, and exposure cap. All non-billable discovery, documentation review, and upstream `v2.6.3 → v2.6.6` analysis are complete.

> **Security Note:** The key pasted into chat should be stored in `SIE_API_KEY` in the Fedora shell environment only (never pasted into files or logs) and rotated if desired after testing.

## 2. Documented Superlinked (`SIE`) Capabilities (`Phase 64B`)

Based on official Superlinked documentation (`superlinked.com/docs/reference/api`, `/docs/integrations`, `/docs/extract/speech`, `/docs/cloud/faq`, `/docs/cloud/recommend`):

| Capability | Endpoint | Compatibility |
| --- | --- | --- |
| Model catalog | `GET https://api.superlinked.com/v1/models` | OpenAI-compatible (metadata) |
| Model recommendations | `recommend(task)` | Native, **0 credits**, no model invoked |
| Chat completions & streaming | `POST https://api.superlinked.com/v1/chat/completions` | OpenAI-compatible (drop-in for `opencode`) |
| Completions / Responses | `POST /v1/completions`, `POST /v1/responses` | OpenAI-compatible |
| Embeddings | `POST /v1/embeddings` | OpenAI-compatible |
| Audio transcription | Listed in `HTTP API Reference` | OpenAI-compatible (needs model ID verification via `GET /v1/models`) |
| Text to Speech | Native `extract/speech` (`voice: "af_heart"`) | **Native SIE schema** (not OpenAI `/v1/audio/speech` unless confirmed) |
| Encode / Score / Extract / Generate | `POST /v1/{encode,score,extract,generate}/:model` | Native SIE endpoints |
| Spend / balance guard | HTTP `402 KEY_SPEND_LIMIT_EXCEEDED` | Hard stop when credit balance cannot cover request |

Documented example chat model: `Qwen/Qwen3.8-27B-FP8` (must be confirmed against the account's live `GET /v1/models` list once authorized).

## 3. Proposed Minimal Live Test Plan (`Phase 64C` Approval Gate)

| Step | Endpoint | Model | Max Output / Payload | Calls | Max Exposure |
| --- | --- | --- | --- | --- | --- |
| 1 | `GET /v1/models` | N/A | Metadata only | 1 | **\$0.00** (non-billable) |
| 2 | `POST /v1/chat/completions` (non-streaming + streaming) | Confirmed chat model (e.g. `Qwen/Qwen3.8-27B-FP8`) | `"Reply with OK"`, `max_tokens=16`, no retries | 2 | Free credits only (\$0 out-of-pocket) |
| 3 | `POST /v1/chat/completions` (tool-call + execution) | Same confirmed model | Single `shell` probe in temp dir, `max_tokens=128`, no retries | 2 | Free credits only (\$0 out-of-pocket) |
| 4 | Interactive `mini --standalone` side-by-side (`UP` vs `RS`) | Same confirmed model | 1 short turn + 1 error recovery + double `Ctrl+C` | 2–4 | Free credits only (\$0 out-of-pocket) |
| 5 | Speech / transcription (only if exposed by `GET /v1/models`) | Confirmed audio model | `"OpenCode Rust speech test."` / 2s local WAV fixture | 0–2 | Free credits only (**skip** if unsupported) |

Total maximum: **1 metadata call + 6–10 tiny inference calls**, strict timeout (`30s`), zero uncontrolled retries, `\$0` out-of-pocket (requires confirming free-tier credit balance in `console.superlinked.com`).

## 4. Existing Verified Offline Parity (Unchanged)

No Rust production files were modified in Phase 64. Previously verified offline evidence remains intact:

- `parity-inventory.mjs`: **PASS** (`217` ops, `216/216` engine methods, `0` stubs).
- Differential corpus (`unshare -r -n`): **`747 / 747 PASS`**.
- Deterministic loopback HTTP tests: `speech::tests` **6/6**, `transcription::tests` **8/8**.
- Mock OpenAI-compatible live TUI/tool/permission matrix (Phase 61C/61D): **13/13 PASS** (exact parity with upstream `v2.6.3`).
- Real production-key Ed25519 signed upgrade (`v2.6.3-rs.2` → `v2.6.3-rs.3`, Phase 61B): **PASS**.
