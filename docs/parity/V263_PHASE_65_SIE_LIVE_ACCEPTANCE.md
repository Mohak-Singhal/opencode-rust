# OpenCode Rust v2.6.3 — Phase 65 Superlinked (`SIE`) Live Acceptance

**Date:** `2026-12-22`
**Environment:** Fedora (`ssh fedora-ts`) + Mac orchestrator
**Pinned Upstream:** `anomalyco/opencode` tag `v2.6.3` (`af61279cc079a90a911258eea4d20790a4ad2ac7`)
**Local Baseline:** `b460c6b` (PR `#7` open against `main`; in-flight `v2.6.3-rs.4` release run `51012748985` untouched)

## 1. Verdict

**BLOCKED — CREDENTIAL OR BILLING APPROVAL REQUIRED**

- `SIE_API_KEY` is securely provisioned on both machines (booleans only verified; zero secret values printed, logged, or committed).
- Tool-side network policy prevented direct automated calls to `api.superlinked.com`, and **Phase 65C** explicitly requires user approval before any metered inference call.
- Zero inference requests were executed; **\$0.00 spent**.

## 2. Credential Discovery (`Phase 65A`)

- **Mac:** `~/.config/opencode/sie.env` exists (`MAC_SIE_ENV_FILE=EXISTS`); not exported in non-interactive subshell (`UNSET`).
- **Fedora:** `~/.config/opencode/sie.env` exists (`FEDORA_SIE_ENV_FILE=EXISTS`); `SIE_API_KEY=SET` both directly and when sourced.
- No secret values were printed, logged, copied into repo files, or committed.

## 3. Documented Capabilities & Pending Live Verification (`Phase 65B–65F`)

- OpenAI-compatible base URL: `https://api.superlinked.com/v1` (EU: `https://eu.api.superlinked.com/v1`)
- Non-billable metadata discovery: `GET /v1/models` (run locally on Fedora with the command provided to the user, then paste the model IDs back to continue).
- Pending user approval (`Phase 65C`):
  1. Confirm free-credit balance in `console.superlinked.com` (`\$0` out-of-pocket).
  2. Authorize the bounded test suite (non-streaming + streaming chat, single tool call/permission probe, `mini --standalone` side-by-side comparison, and audio only if exposed by `GET /v1/models`).

## 4. Parallel CI & Release Status (Untouched)

- **PR #7 (`parity/v263-phase59-62` → `main`):**
  - **PASS:** `GitGuardian Security Checks`, `Gitleaks history scan`, `Signed installer and package manifests`, `fmt / clippy / audit / parity / test` (`11m32s`), `Release build + Bun workers (ubuntu-latest)` (`19m11s`).
  - **Pending:** `Release build + Bun workers (macos-latest)`, `Windows x86_64 fmt / clippy / check / test / package`.
- **Release run `51012748985` (`v2.6.3-rs.4`, untouched):**
  - **PASS:** `bump`, all 5 `ci` jobs, `tag`, `release / verify-tag`, `release / package (ubuntu-latest, linux-x64)`.
  - **In progress:** `macos-latest` (`darwin-arm64`), `windows-latest` (`windows-x64`).
