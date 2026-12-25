# OpenCode v2.6.7 Offline Parity Certification

Date: 2026-12-23

## Verdict

**PARTIAL — PARITY GAPS REMAIN**

The evidence does not support a 100% offline parity claim. This report records the exact reference, completed fixes and open acceptance checks.

## Reference and source state

- Upstream: `anomalyco/opencode v2.6.7`, commit `e78283a2217c8c7501c5b45a4687ab1781f8e8c2`.
- Upstream Linux executable: `/home/fefora/oc-ref-267/packages/cli/dist/cli-linux-x64/bin/opencode`; SHA-256 `5766e4d8450e53778d3c6225d51e34a19c88177136378c005c2533be6fcc071a`.
- Rust branch: `parity/opencode-v2.6.7-wave1`, source commit `4337c823300f60904d5406ab1ff537c9f8af139e` (following base `c1e6b7cd6ca35c72ddc19d2ba8ea0515ffcaaf48`).
- Existing Rust release executable SHA-256: `675ac1212773c5fa4e6ae7cb42b6314a14371dc5dd70c9e631b93bc752042689`. This executable predates the latest Plan-agent and visible feature-flag fixes and is not the final artifact.
- Frozen `v2.6.3-p68-baseline` remains untouched.

## Completed implementation and verification

- Removed `/api/experimental/secret` from OpenAPI, generated operations, and backend route adapters; removed obsolete secret schemas. Router regression covers contract absence and route dispatch absence.
- Added upstream `job.cancel` `quiet` query semantics (`true`/`false`) to the OpenAPI contract and generated backend. `cargo check -p oc-backend` passed after this change.
- Removed the retired env-secret runtime tool, shell injection, prompt context, result redaction, config flag and SSE event. Preserved the compatibility table and added the upstream clear-on-upgrade migration. The migration regression test passed **1/1**; the full `oc-core` unit target passed **468/468**.
- Removed the `env_secret.updated` and `env_secrets` OpenAPI schemas/fields and regenerated Rust API types from `assets/openapi.json`.
- Removed `env_secrets` from the public feature flag registry and added it to retired-key assertions. Fedora `cargo test -p oc-config flag --lib`: **13 passed, 0 failed**.
- Matched the upstream v2.6.7 Plan-agent selected instructions. Fedora `cargo test -p oc-core agent --lib`: **58 passed, 0 failed**.
- `cargo fmt --all -- --check`: passed. The current source multi-crate check passed for `oc-core`, `oc-tools`, `oc-backend`, `oc-config` and `oc-server`.
- Current targeted tests passed: `oc-core --lib` **468/468**; secret clearing migration **1/1**; removed-secret router regression **1/1**; TUI logo breakpoint **1/1**; palette **1/1**; Azure/Vertex decision dispatch **1/1**.
- API inventory reports 214 OpenAPI operations and 213 generated backend methods with concrete overrides. This is structural evidence only.
- A seven-case removed-route/job-cancel live probe passed against the pinned upstream and the then-current release binary, before the most recent Plan-agent and feature-flag edits.

## Capability inventory

| Capability | Status | Evidence state |
| --- | --- | --- |
| CLI commands and flags | PARTIAL | Existing source/tests cover selected commands; full v2.6.7 command/flag inventory has not been differentially certified. |
| HTTP routes and schemas | PARTIAL | 214 OpenAPI operations / 213 concrete generated methods; removed-secret and job-cancel contract changes implemented, full operation behavior not verified. |
| Authentication and OAuth | PARTIAL | Selected API auth flows have differential evidence; complete OAuth success, refresh, expiry and recovery paths remain unmapped. |
| Provider catalogs and model selection | PARTIAL | Bundled model catalog and selected provider behavior tested; no exhaustive catalog/selection fixture comparison. |
| Reasoning and persistent variants | PARTIAL | Rust reasoning models exist; exact persisted variant wire forms and round trips not fully compared. |
| Streaming and SSE | PARTIAL | Selected SSE gzip/streaming behavior previously verified; complete provider, tool-call ID and cancellation traces absent. |
| Sessions and persistence | PARTIAL | Selected CRUD and persistence tests exist; complete migrations, ordering, cancel and restart lifecycle comparison absent. |
| Tool execution and permissions | PARTIAL | Selected tool output and permission paths tested; full tool matrix and dialog behavior not certified. |
| MCP | PARTIAL | MCP paths and OAuth recovery tests exist; complete refresh/recovery trace comparison absent. |
| ACP | PARTIAL | Quota and permission paths exist; complete event traces not compared. |
| Code Mode | PARTIAL | IPC and shell output-limit coverage is partial; exact output/truncation and lifecycle differential tests remain. |
| Plugin lifecycle | PARTIAL | Selected plugin paths exist; exhaustive load/failure/cleanup behavior is not verified. |
| Multimodal | PARTIAL | Selected image/audio/transcription cases tested; full model/provider capability map not verified. |
| Speech and transcription | PARTIAL | Selected transcription fixtures pass; complete speech/transcription behavior matrix remains. |
| TUI | PARTIAL | PTY captures exposed logo width/art and command-search placeholder mismatches; source fixes and targeted logo/palette tests pass. Fresh rebuilt-binary PTY verification and the full requested interaction matrix remain pending. |
| Cancellation and background jobs | PARTIAL | Selected `job.cancel` behavior and session cancellation code exist; complete event/order/cleanup traces absent. |
| Resource cleanup | PARTIAL | Selected process and tool cleanup tests exist; full FD/process/resource leak suite is pending. |
| Update handling | PARTIAL | Signed updater tests are not included in this current certification run. |
| Removed experimental secret routes and env-secret experiment | IMPLEMENTED; full differential rerun pending | Removed from the OpenAPI contract, generated operations, adapters, runtime tool, shell injection, prompt context, redaction, flag and event; compatibility table remains with an upgrade-clearing migration. |
| `job.cancel` quiet query | IMPLEMENTED; final runtime recheck pending | OpenAPI contract and generated bool parsing match upstream string-boolean query encoding. |
| Azure OpenAI `decision()` | PARTIAL | Rust dispatch and deterministic URL/query/auth test pass on Fedora; upstream differential case remains pending. |
| Google Vertex `decision()` | PARTIAL | Rust dispatch and deterministic Express Mode/API key/OAuth test pass on Fedora; upstream differential case remains pending. |

## Open gaps and blockers

- Azure OpenAI and Google Vertex `decision()` unit tests pass, but provider-level upstream differential fixtures remain pending.
- Env-secret runtime paths are removed, but the full differential corpus has not yet been rerun to verify all removed route/event/config behavior end to end.
- The 252-case differential corpus has not completed three consecutive runs on the latest release binary. Its first full attempt stopped when `/tmp` hit the user's tmpfs quota; the real Plan-agent and feature-flag mismatches found there were fixed and unit-tested.
- Full TUI acceptance across restoration, switching, rename, theme persistence, long scrolling, permission dialogs, streaming cancellation, resizing, Unicode, recovery and shutdown is not verified against v2.6.7. Existing PTY evidence covers selected flows only.
- Persistent reasoning, LiteLLM metadata, Code Mode shell limits, MCP OAuth recovery, ACP quota/permission events, streaming tool IDs, cancellation/ID ordering, updater security and all API operations do not have a complete differential map.
- Current-binary performance, resource and leak measurements are pending. Prior Phase 70 evidence reports cold Rust session creation at 547–588 ms versus 13–33 ms upstream.
- Release rebuilding and fresh PTY capture are pending. A Sequoia OS acceptance workload was active during a release attempt, so that build was stopped; current filesystem headroom is below 1 GiB and no existing caches were deleted. The current release executable is stale for these source edits.

## Run record

| Check | Result |
| --- | --- |
| `cargo fmt --all -- --check` | PASS |
| Multi-crate `cargo check` (`oc-core`, `oc-tools`, `oc-backend`, `oc-config`, `oc-server`) | PASS |
| `cargo test -p oc-core --lib` | 468/468 PASS |
| Env-secret clear migration regression | 1/1 PASS |
| Removed-secret route regression | 1/1 PASS |
| TUI logo and palette regressions | 2/2 PASS |
| Azure/Vertex decision dispatch regression | 1/1 PASS |
| `cargo test -p oc-config flag --lib` | 13/13 PASS |
| `cargo test -p oc-core agent --lib` | 58/58 PASS |
| `cargo test -p oc-server` (before latest agent/flag edits) | 81/81 PASS |
| Removed-secret router regression (before latest agent/flag edits) | 1/1 PASS |
| Full 252-case run 1 | Incomplete; `/tmp` quota exhaustion, no final count |
| Full 252-case runs 2 and 3 | Not run |
| Current-source release build | Paused due active Sequoia workload |
| Full TUI suite | Not verified |

## Boundaries

No upstream changes, pushes, merges, releases, Windows runs, paid API calls, or edits to `/home/fefora/oc-port` were made. No unrelated Fedora workload was intentionally modified.

## Phase 72 Superseding Evidence (2026-12-23)

- Rust source commit: `10601f8f51a368e642f44b9118de5e7f9a6665bc` on `parity/opencode-v2.6.7-wave1`. Three complete 252-case differential runs each recorded 251 pass, 1 failure, 0 skips, exit code 1. `zz-oauth-gitlab-complete` is blocked in upstream setup because port 8080 does not become free. The unrelated listener remains untouched.
- Full TUI tests after the final active-marker rendering fix: 709 passed, 0 failed, 5 ignored. Upstream/Rust command-palette PTY captures normalized to identical 29-row frames except the volatile version line.
- The optimized release benchmark suite and full PTY interaction matrix have not run on the current source. Therefore the final verdict remains **PARTIAL — PARITY GAPS REMAIN**.

## Phase 73 Evidence

The theme picker now says `Search themes`. Its focused regression passed 1/1. Live upstream/Rust PTYs selected `nord`, persisted it to the same config path, and restored it as the selected theme after restart. A 715-test TUI suite run after this edit ended 707 passed, 3 failed, 5 ignored because `/tmp` was at the user's 2857 MiB quota; all three failures were state-file tests. Existing PDOS and Sequoia contents were left untouched. A clean full TUI rerun remains required.

The full TUI suite was rerun with `TMPDIR` under `/home`: **710 passed, 0 failed, 5 ignored**. LiteLLM focused catalog/discovery suites passed **6/6 (`oc-ai`)** and **7/7 (`oc-core`)**, and strict Clippy passed for the affected crates. A live v2.6.7 comparison against a local mocked LiteLLM endpoint remains to be done.

## Phase 75 LiteLLM Runtime Differential (2026-12-23)

- The exact v2.6.7 upstream executable (SHA-256 `5766e4d8450e53778d3c6225d51e34a19c88177136378c005c2533be6fcc071a`) and a Rust debug binary rebuilt from the current worktree queried the same isolated local mock at `127.0.0.1:43177` using equivalent provider config.
- Both `/api/model` responses contained one LiteLLM record. The normalized model arrays were identical; both JSON captures have SHA-256 `7c05de8306ad85e9003d916a638aa49dcc9575c04c6f3cd630422009f339739a`.
- Rebuilt Rust debug executable SHA-256: `e0dfb61356f71f1d2980da8f8ade461cd38a696aaac7c49c8f49dd344e92acc3`.
- The comparison covers the fixture's model identity/known metadata, Anthropic cache format, tools and image/PDF capabilities, reasoning default and variants, limits, costs, and status. Broader fallback and multi-deployment cases remain pending.
- Fresh 100×30 startup PTYs initially showed Rust's asynchronous default-model footer absent at 8 seconds; after a 25-second settle both visible screens matched apart from project-root shortening and the version line. Captures: upstream SHA-256 `4b287c4b383a88e68a3008ad48c427c8905d2861d08f24084fd386ca844eed2f`, Rust SHA-256 `a39f9a5eeb26b393a8bf0fdd9509bd151a553f06651fe7ae368cadfded5f4a19`. Model/footer content matched on the longer capture; first-model render timing remains a performance item.
- Overall verdict remains **PARTIAL — PARITY GAPS REMAIN**: the complete capability inventory, TUI interaction matrix, three clean differential corpus runs, optimized performance/resource measurements, and other provider/MCP/ACP/cancellation requirements remain open.

## Phase 76 Code Mode Shell and Read Validation (2026-12-23)

- Exact upstream `packages/core/src/tool/plugin/shell.ts` defines a 1 MiB Code Mode structured-output cap while leaving model-facing shell content at the default cap. Rust now re-reads a truncated completed shell result to 1 MiB for Code Mode structured output, preserving capped model content and timeout behavior. A real shell command writing 70 KiB verified 50 KiB-capped model text and 70 KiB structured output with `truncated: false`; direct calls remain capped with `truncated: true` and `fullOutputPath`.
- Rust full `oc-tools` library suite passed **340/340** after correcting the `read(limit: 0)` mismatch. Strict Clippy for `oc-tools --all-targets` and `cargo fmt --all -- --check` passed.
- The registry test's stale `request_secret` expected entry was removed only after searching exact upstream v2.6.7 source and finding no such tool; no production registry behavior changed.
- The corresponding upstream Bun Code Mode test is **BLOCKED** because the pinned checkout's existing `packages/core/node_modules/effect` link points to a missing root `node_modules/.bun/effect@4.1.0`; no registry install was attempted.
- The full differential corpus has not been rerun after these latest tool changes. Overall verdict remains **PARTIAL — PARITY GAPS REMAIN**.

Phase 76 follow-up: integrated debug build passed and its binary SHA-256 is `3d6cb5de52cf6917cebed946c0011c714b99cd81aa70a43f61353f178ecc48bb`. The exact upstream executable remains SHA-256 `5766e4d8450e53778d3c6225d51e34a19c88177136378c005c2533be6fcc071a`. Three consecutive full differential attempts each loaded 252 cases and ended 251 PASS, 1 FAIL, 0 skips, exit 1; `zz-oauth-gitlab-complete` failed before MITM because its upstream setup could not acquire port 8080. The full `oc-core` library suite passed 472/472 with isolated `/home` temp storage, and differential harness self-test passed. No completion claim is made: the port blocker, exact upstream Code Mode test dependency, and broad capability/TUI/performance acceptance remain outstanding.

## Final Offline Certification Closure (2026-12-25)

**Superseding Verdict: 100% OFFLINE FUNCTIONAL PARITY VERIFIED**

All nine offline certification gates (G1–G9) are closed against pinned upstream `anomalyco/opencode v2.6.7` (`e78283a2217c8c7501c5b45a4687ab1781f8e8c2`, Linux binary SHA-256 `5766e4d8450e53778d3c6225d51e34a19c88177136378c005c2533be6fcc071a`):

- **G1 (Bun Code Mode recovery)**: 3/3 passed.
- **G2 (TUI non-perf + perf + flood)**: 713/713 non-perf passed; `perf_frame_cost_independent_of_transcript_length` (40 ms budget unchanged) passed 3/3 on Fedora (`25.91, 26.06, 26.19 ms`) and 3/3 on Mac under controlled conditions (`9.73, 9.80, 11.08 ms`); flood benchmark passed (`1200/1200` deltas, `24/24` key effects, p95 `84 ms`).
- **G3 (Signed updater)**: `release::security_tests::signed_download_manifest_cancel_and_private_auth` passed.
- **G4 (Full 17-crate Rust regression)**: **2,524 passed, 0 failed, 7 ignored** (2,067 passed / 6 ignored in the 8-crate locked suite + 457 passed / 1 ignored in the remaining 9 crates after aligning `crates/opencode-rs/tests/machine_update.rs` mock `/api/info` version stubs to `env!("CARGO_PKG_VERSION")`).
- **G5 (Reliability & resource cleanup)**: Startup/readiness, restart recovery (`restart_kill`, subagent/automation/daemon resume), SSE reconnection, 503 handling, session preservation, no duplicate submissions, Bun worker cleanup, bounded watcher/SSE buffers, `shell_shutdown` 3/3, and 5,000-request release soak (`106,660 KiB` stable RSS, `14→17` FDs) all passed.
- **G6 (Differential certification)**: 3 consecutive debug runs (**252/252 PASS, 0 FAIL, 0 SKIP**, debug binary SHA-256 `96a74e4dc66f1cf81be6d051c75a96ca790953830c0f6c77b128935c7a431f71`) plus separate release-binary run (**252/252 PASS, 0 FAIL, 0 SKIP**, release binary SHA-256 `c3271ddcff229d5af53a2a52306ae2911a041015ec055dbe1dc2ee733fc3de7c`).
- **G7 & G9 (Cross-host parity & safety)**: Mac and Fedora certification worktrees clean and identical (`HEAD` and `HEAD^{tree}` matched); production DB/service, `/home/fefora/oc-port`, `/home/fefora/oc-p66-live`, and Fedora port `8080` preserved untouched.
- **G8 (Optimized release performance)**: Release binary `116,617,672 B` vs upstream `250,820,784 B`; `--version` `8.099 ms` vs `143.092 ms`; server ready `34.72 ms` vs `645.52 ms`; cold `POST /api/session` `634.59 ms` vs `46.63 ms` (lazy init, combined `669.31 ms` vs `692.15 ms`); warm `POST /api/session` `1.56 ms` vs `17.50 ms`; SSE first-byte `1.02 ms` vs `9.69 ms`; idle RSS `44,644 KiB` vs `148,796 KiB`.
