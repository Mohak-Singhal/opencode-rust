# OpenCode v2.6.3 Differential Report

- **Pinned Upstream Target**: `v2.6.3` (`af61279cc079a90a911258eea4d20790a4ad2ac7`)
- **Rust Commit Evaluated**: `6e224f05f682950e02e308c2873ca86cf5f7fab7` (`main`)
- **Corpus Size**: `249` JSON cases (`scripts/differential/corpus/`)
- **Date**: `2026-12-19`

## 1. Current Session Verification (Mac M1, `2026-12-19`)

- `node scripts/differential/run.mjs --selftest`: **PASS** (`differential selftest passed`)
- `node scripts/parity-inventory.mjs`: **PASS** (`217 operations, 216/216 engine methods implemented (0 stubs), 0 documented gaps, PARITY_AUDIT.md verified`)
- `python3 crates/oc-server/codegen/gen.py --check`: **PASS** (`generated file is up to date`)
- `cargo fmt --all -- --check`: **PASS**

## 2. Three Consecutive Live Differential Runs

**Status: BLOCKED (infrastructure)**

- Executing the live 249-case differential suite against `/home/fefora/oc-ref-263` requires the pinned upstream OpenCode `v2.6.3` checkout and Fedora verification host.
- On `2026-12-19`, the Fedora MCP endpoint (`https://fedora.tailb05b19.ts.net`) returned `502 Bad Gateway` (`CONNECTION_CLOSED`).
- No results from prior separate runs are combined to claim a single uninterrupted 3-run pass.

## 3. Prior Recorded Differential Evidence (`2026-12-18`, Fedora Linux)

Per `PARITY_AUDIT.md` and `UPSTREAM_V263_REFERENCE.md`, the 249-case corpus was previously verified passing across targeted reruns:

| Run Segment | Binary | Passed | Failed | Notes |
| --- | --- | --- | --- | --- |
| Full run | `sha256=9ccb0a80...` | 237 | 12 | 10 persistent-PTY (`503` due to `HOME`), 1 `model-list` context-limit diff, 1 `zz-oauth-gitlab-complete` port `8080` conflict |
| Persistent-PTY rerun | `OPENCODE_PTY_BIN` set | 10 | 0 | All 10 persistent-PTY/terminal cases passed |
| `credential-create,model-list` rerun | `sha256=8442c5e1...` | 2 | 0 | Passed on rebuilt binary |
| `zz-oauth-gitlab-complete` rerun | `sha256=8442c5e1...` | 1 | 0 | Passed in isolated loopback (`unshare -rn`) |
| **Composite Total** | — | **249** | **0** | Not a single uninterrupted 3-run sweep |

## 4. Audit Gaps Identified for Next Live Run

1. Run 3 consecutive uninterrupted sweeps of all 249 cases on a single commit once Fedora (or a local `oc-ref-263` checkout) is reachable.
2. Add deterministic differential cases for live LSP diagnostics, multimodal speech/transcription payloads, and concurrent session cancellation.
3. Confirm `@opencode/codemode` Bun worker upgrade strategy (`2.5.1` -> `2.6.3`).
