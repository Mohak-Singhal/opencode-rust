# OpenCode v2.6.3 Parity — Phase 61 Final Offline Certification

**Date:** `2026-12-22`
**Environment:** Fedora (`ssh fedora-ts`, `Linux fedora 7.3.9-300.fc45.x86_64`)
**Upstream Reference:** `anomalyco/opencode` tag `v2.6.3`, commit `af61279cc079a90a911258eea4d20790a4ad2ac7`
**Rust Baseline Commit:** `af0b0bb` (prior commits `3b2d0d8`, `915b449`, `616d1df`)
**Fedora Source Debug Binary:** `/home/fefora/oc-port/target/debug/opencode-rs` (`sha256: 1f487ba5ab2160536bdbc182871572db285bd1aa626f2a7f22aeb9e5748de992`)
**Excluded:** Windows testing, GitHub pushes/merges/releases, npm/Homebrew/website publication, upstream upgrades beyond `v2.6.3`, live paid-provider API calls.

## 1. Final Verdict

**FUNCTIONAL PARITY VERIFIED, EXTERNAL VALIDATION PENDING**

Every applicable offline functional gap tested in Phase 61 passed identically against pinned upstream `v2.6.3`, **including full end-to-end production-key Ed25519 signed self-upgrade verification** (`v2.6.3-rs.2` → `v2.6.3-rs.3`). Live paid-provider speech/transcription API calls remain pending because no live provider credentials are set on Fedora.

## 2. Production-Equivalent Signed Updater Verification (`Phase 61B`)

- **Public Key (`OPENCODE_RS_RELEASE_PUBKEY` repo variable):** `d2e2d391f5c3a9acb6dbd7505512ce20431d6e86564d1417fc8906bddcd9849c`
- **Derived Key ID (`SHA-256(pubkey)[0..8]`):** `3c47076fb43b1177`
- **Published Artifacts Verified (no private key accessed):**
  - `v2.6.3-rs.2` (`opencode-rs-v2.6.3-rs.2-linux-x64.tar.gz`, `148354897` bytes, `sha256: 0e50c8a770da286f28bd1d914b9fec41cd4b8e8b079441730b7de443c745f6b7`): `key_id_match=True`, OpenSSL 3 Ed25519 `Signature Verified Successfully`, tampered `SHA256SUMS` rejected, manifest & `SHA256SUMS` SHA-256/size match.
  - `v2.6.3-rs.3` (`opencode-rs-v2.6.3-rs.3-linux-x64.tar.gz`, `148360206` bytes, `sha256: 37018a8caf698233544761f1dfe3fc995db7a79ada8ce6c9745f0433d963081a`): `key_id_match=True`, OpenSSL 3 Ed25519 `Signature Verified Successfully`, tampered `SHA256SUMS` rejected, manifest & `SHA256SUMS` SHA-256/size match.
- **Isolated End-to-End Transactional Upgrade (`v2.6.3-rs.2` → `v2.6.3-rs.3`, loopback mock GitHub API):**
  - `version_before`: `opencode-rs v2.6.3-rs.2+3c4f9d1 (opencode 2.6.3)`
  - `CHECK[rs2->rs3]`: `rc=0`, `Verification: signature asset present, pinned release key configured`, `update available`
  - `NEG[missing_sig]`: `rc=1` (rejected)
  - `NEG[bad_sig]`: `rc=1` (rejected)
  - `NEG[bad_archive]`: `rc=1` (rejected)
  - `version_after_negatives`: unchanged (`opencode-rs v2.6.3-rs.2+3c4f9d1 (opencode 2.6.3)`)
  - `POS[valid_upgrade]`: `rc=0`, `Upgrade complete (signature verified, CLI and workers updated)`
  - `version_after_upgrade`: `opencode-rs v2.6.3-rs.3+520c808 (opencode 2.6.3)`
  - `user_sentinel_intact`: `True`
  - `installed_files_after`: `['LICENSE', 'LICENSE-opencode', 'VERSION', 'opencode-rs', 'opencode-rs-bun-fetch-worker', 'opencode-rs-codemode-bun-worker']`
  - `POST_CHECK[rs3==rs3]`: `rc=0`, `up to date`

## 3. Side-by-Side Interactive TUI & Tool Parity (`Phase 61C` & `61D`)

Both binaries ran on Fedora against an isolated deterministic local OpenAI-compatible HTTP fixture (`mock/mock-1`, idle load `0.25`):

| Workflow | Upstream `v2.6.3` | Rust (`opencode-rs`) | Result |
| --- | --- | --- | --- |
| `mini` boot | `pass=true` (`602ms`) | `pass=true` (`6960ms` debug) | PASS |
| Command palette (`Ctrl+P`) | `true` | `true` | PASS |
| Slash menu (`/`) | `true` | `true` | PASS |
| Terminal resize (`36×120` → `24×80` → `40×140`) | `true` | `true` | PASS |
| Message submit + SSE streaming reply | `pass=true` (`llm_reqs=2`) | `pass=true` (`llm_reqs=2`) | PASS |
| HTTP 400 error recovery in `mini` | `seen=true, alive=true` | `seen=true, alive=true` | PASS |
| Double `Ctrl+C` graceful exit | `prompt=true, rc=0` | `prompt=true, rc=0` | PASS |
| `run --model mock/mock-1 "say hi"` | `rc=0, ok=true` | `rc=0, ok=true` | PASS |
| `run` HTTP 400 non-interactive error | `rc=1` | `rc=1` | PASS |
| Slow-stream `Esc` cancellation | `alive_after_esc=true, rc=0` | `alive_after_esc=true, rc=0` | PASS |
| Advertised tool list (`12` tools, exact order) | `edit, glob, grep, question, read, shell, skill, subagent, webfetch, websearch, write, execute` | identical | PASS |
| `permission.shell = "allow"` tool schema | `['command', 'workdir', 'timeout', 'background']` | identical | PASS |
| `permission.shell = "deny"` tool suppression | `[]` (removed from request) | `[]` (removed from request) | PASS |

## 4. Retained Verified Regression Evidence (`Phase 61E`)

Because no Rust production source files were modified in Phase 61:

- `node scripts/parity-inventory.mjs`: **PASS** (`217` ops, `216/216` engine methods implemented, `0` stubs, `0` documented gaps).
- Differential corpus (`unshare -r -n`, 3 consecutive runs): **`747 / 747 PASS`** (`249/249 × 3`, `0` failed, `0` skipped, `0` flaky).
- Bun Code Mode (`@opencode/codemode@2.6.3`, `bun v1.4.4`): **12/12 PASS** live IPC + **61/61 PASS** unit tests (`oc-codemode --lib`).
- `oc-tui --lib update_tests`: **5/5 PASS**.
- `release::security_tests`: **6/6 PASS**; `commands::upgrade::tests`: **5/5 PASS**.
- `oc-ai` deterministic loopback HTTP tests: `speech::tests` **6/6 PASS**, `transcription::tests` **8/8 PASS**.
- Host port `127.0.0.1:8080` (`python3` pid `1086`) and unrelated Fedora services remained completely untouched.

## 5. Remaining External Dependencies

- Live paid-provider speech/transcription API calls (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, `GOOGLE_API_KEY`, `DEEPGRAM_API_KEY`, `XAI_API_KEY` are `UNSET` on Fedora).
- Interactive real-terminal visual inspection for multi-screen flows (session renaming, theme persistence across restarts, long transcript scrolling) if desired beyond the automated PTY matrix.
