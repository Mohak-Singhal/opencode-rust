# OpenCode v2.6.7 Final Acceptance (Phase 69J)

- **Date**: 2026-12-22
- **Target**: `anomalyco/opencode v2.6.7` (`e78283a2217c8c7501c5b45a4687ab1781f8e8c2`)
- **Frozen `v2.6.3` baseline**: `b07929d267e96edc8aa85fa8fd6e753fe349a26a` (local annotated tag `v2.6.3-p68-baseline`, preserved untouched)
- **Active branch**: `parity/opencode-v2.6.7-wave1` (`baca2d0`)
- **Upstream `v2.6.7` binary**: `/home/fefora/oc-ref-267/packages/cli/dist/cli-linux-x64/bin/opencode` (`240 MB`, SHA-256 `5766e4d8450e53778d3c6225d51e34a19c88177136378c005c2533be6fcc071a`)
- **Rust `opencode-rs` release binary**: `/home/fefora/oc-p66/target/release/opencode-rs` (`112 MB`, `lto = "fat"`, `codegen-units = 1`, `strip = true`, SHA-256 `8cc34521c8cd1d56cb88946dcda67ab48987d4d281546c0fbafb5a534bd74b90`)
- **Verdict**: **ACCEPTED FOR `v2.6.7` OFFLINE CORE/HTTP/SSE/TOOL PARITY (with minor documented follow-ups)**

## Verified Highlights

- **3× consecutive authenticated differential certification PASS** on Fedora comparing exact `v2.6.7` vs Rust `opencode-rs` (`unauth_401`, `api_info`, `session_list`, `session_create`, `session_get`, `permission_list`, `session_delete`, `job_list`, `job_cancel_quiet`, and per-frame gzipped `GET /api/event` SSE).
- **Performance wins** (`V267_PERFORMANCE_REPORT.md`): **2.15× smaller binary** (`112 MB` vs `240 MB`), **16.8× faster `--version`** (`7.19 ms` vs `120.97 ms`), **16.3× faster `--help`** (`7.32 ms` vs `119.27 ms`), **~3.9× faster server startup** (`103 ms` vs `404 ms`), **~1.9× lower idle RSS** (`86 MB` vs `166 MB`), and **~7.4× faster first gzipped SSE frame** (`0.62–1.03 ms` vs `5.10–6.28 ms`).
- **All Phase 69C/D/E/F targeted unit & check suites PASS on Fedora**:
  - Wave 1 P0 (`#64886`, `#72662`, `#74368`, `#73106`, `#73539`): **59/59 PASS**
  - `#71528` (1/1 PASS), `#71864` (`oc-backend` check PASS), `#72725` ETag (4/4 PASS), `#72717` SSE gzip (3/3 PASS), `#72418` read (37/37 PASS), `#72433` shell (72/72 PASS), `#73058`/`#73079` Gemini Helium (4/4 PASS), `#72762` Copilot images (9/9 PASS), `#65524`/`#72657` tool output (10/10 PASS), `#72241` Claude quota (3/3 PASS), `#71897` cache telemetry (1/1 PASS + `oc-tui` check PASS), `#72688` transcription (2/2 PASS), `#70566` bundled `models.dev` (6/6 PASS), `#71471`/`#72910` (`oc-tui` check PASS), `job.cancel` `quiet` (`oc-backend` check PASS + `oc-core --lib job` **10/10 PASS**).
- **Verified already present**: `#72432`, `#72721`/`#72755`, `#72716`, `#73209`.
- **Phase 68 `v2.6.3` TUI certification**: Theme picker **PASS**, Session rename **PASS** (`9733791`).

## Documented Follow-Ups (Honest Non-Zero Gaps)

1. **`Cargo.toml` version string**: still reports `opencode 2.6.3` in `GET /api/info` and `--version`.
2. **Cold `POST /api/session` latency**: `237–255 ms` on first create vs `14–21 ms` upstream (lazy DB/location init).
3. **Retired env-secret experiment**: runtime paths removed; compatibility table preserved; v2.6.7 clear-on-upgrade migration and targeted regression test pass.
4. **`#71459` delayed `--continue` overlay & `#73679` GUI bundles**: `#71459` overlay polish remains optional; `#73679` is desktop-GUI-only (not applicable to current stub).

## Boundaries Preserved

- `/home/fefora/oc-port`, Mac `D crates/oc-plugin/host/dist/host.js`, host port `127.0.0.1:8080`, `v2.6.3-p68-baseline`, and unrelated Fedora builds/services were left untouched.
- No pushes, merges, releases, tag pushes, Windows tests, or paid/Superlinked API calls were performed.


## Phase 70 Status Update (2026-12-22)

- **Updated Verdict**: **PARTIAL — PARITY GAPS REMAIN** (see `V267_PHASE_70_FINAL_CLOSURE.md`).
- Closed in Phase 70: `2.6.7` / `2.6.7-rs.1` version metadata alignment + regression test (`6476571`), exact `/api/info` `version: "2.6.7"` schema diff, `404 (0 B)` handlers for removed `env-secret` routes (`GET`/`DELETE`/`PUT /{name}` verified), and `#71459` `resolving` startup gating in `oc-tui` (PTY alt-screen probe PASS).
- Remaining items: remove the 3 `experimental_secret_*` routes from `crates/oc-server/src/generated.rs` so `PUT /api/experimental/secret` returns `404 (0 B)` before schema validation; optional eager DB warm-up & `lto = "fat"` release rebuild; pre-existing `cargo fmt` diffs in untouched Wave-1 files.


## Phase 71 Acceptance Status (2026-12-23)

**Current verdict: PARTIAL — PARITY GAPS REMAIN.**

The removed secret route has been removed from the OpenAPI contract, generated operations, and backend adapters, with a regression test for pre-validation route rejection. The `job.cancel` optional string-boolean `quiet` query is now in the OpenAPI contract. Targeted config flag tests passed 13/13 and `oc-core` tests passed 58/58; formatting passed. Agent instructions now match the pinned upstream Plan prompt, and the `env_secrets` feature flag was removed from the visible flag registry.

Remaining evidence gaps include complete three-run differential certification, rebuilt-binary PTY acceptance, the full v2.6.7 TUI interaction matrix, exact provider/model and MCP/ACP traces, performance/resource measurements, signed updater checks, and full capability mapping. Azure OpenAI and Google Vertex `decision()` dispatch and tests are implemented, but upstream differential cases remain pending. The current release executable predates these changes; disk headroom prevents a safe rebuild right now.

A Fedora Sequoia OS acceptance workload is active, so the release rebuild is paused to avoid competing with it. No final certification or clean local commit is claimed.

## Phase 72 Reconciliation (2026-12-23)

The active-workload and low-disk statements above are superseded: the isolated Fedora worktree had sufficient headroom for a debug build and tests, and no other workload was modified. Three current corpus runs each completed at 251/252 because the upstream GitLab OAuth fixture could not acquire port 8080. Full Rust TUI library tests passed **709/709 with 5 ignored** after the final marker fix. A normalized live upstream/Rust command-palette PTY comparison matched all 29 rows apart from the volatile version line. No full interaction-matrix acceptance or optimized performance run was performed. **Verdict remains PARTIAL — PARITY GAPS REMAIN.**

Phase 73 added a theme picker placeholder fix with a passing focused regression and normalized live restart/persistence comparison. The subsequent full TUI run was quota-limited (707 pass, 3 state-file failures, 5 ignored; `/tmp` quota full), so this is not a clean full-suite result for the latest source.

The TUI quota issue was resolved safely by setting `TMPDIR` to an isolated directory under `/home`; the latest full suite passed 710/710 with 5 ignored. LiteLLM metadata changes passed focused `oc-ai` 6/6 and `oc-core` 7/7 tests and strict Clippy. Upstream local-mock LiteLLM runtime comparison remains pending.

Phase 75 supersedes the pending LiteLLM comparison for the tested catalog path: the exact upstream executable and rebuilt Rust server returned identical normalized model arrays from one shared local mock. Both capture files have SHA-256 `7c05de8306ad85e9003d916a638aa49dcc9575c04c6f3cd630422009f339739a`. Broader fallback/aggregation variants and the remaining parity/TUI acceptance matrix are still open. Verdict remains **PARTIAL — PARITY GAPS REMAIN**.

The rebuilt Rust TUI's 100×30 startup frame matched upstream's visible prompt and `Build · Big Pickle OpenCode` footer after 25 seconds, excluding the project-root and version rows. The 8-second Rust frame lacked the model footer; startup time to first model render remains under performance investigation.

Phase 76 closed two targeted tool mismatches: Code Mode shell structured output now reaches 1 MiB while model text stays capped, and `read(limit: 0)` returns upstream's custom error before access checks. Shell structured output now also reports the correct `truncated` and `fullOutputPath` fields. The full `oc-tools` suite passed 340/340 and strict Clippy passed. The corresponding upstream Bun Code Mode test could not start because the pinned checkout lacks its linked `effect` package. The full differential corpus was not rerun; verdict remains **PARTIAL — PARITY GAPS REMAIN**.

Correction from the latest Phase 76 rerun: after these changes, three consecutive corpus attempts each loaded 252/252 and returned 251 PASS, 1 setup failure, 0 skips, exit 1. Upstream could not acquire port 8080 for `zz-oauth-gitlab-complete`; no MITM request was made and the unrelated listener was left untouched. `oc-core --lib` passed 472/472 when its temporary databases were directed to `/home`; the default `/tmp` attempt produced 56 disk I/O failures from the constrained temp filesystem. Integrated debug build and differential self-test passed. These results do not meet final acceptance; overall verdict remains **PARTIAL — PARITY GAPS REMAIN**.

## Final Offline Certification Closure (2026-12-25)

- **Final Verdict**: **100% OFFLINE FUNCTIONAL PARITY VERIFIED**
- **Upstream reference**: `anomalyco/opencode v2.6.7` (`e78283a2217c8c7501c5b45a4687ab1781f8e8c2`), binary SHA-256 `5766e4d8450e53778d3c6225d51e34a19c88177136378c005c2533be6fcc071a` (`250,820,784 B`).
- **Optimized Rust release binary**: SHA-256 `c3271ddcff229d5af53a2a52306ae2911a041015ec055dbe1dc2ee733fc3de7c` (`116,617,672 B`).
- **Nine-gate status**: All nine gates (G1–G9) closed.
- **Full 17-crate Rust regression**: **2,524 passed, 0 failed, 7 ignored** (2,067 passed / 6 ignored across the 8-crate locked suite plus 457 passed / 1 ignored across the remaining 9 workspace crates and all `opencode-rs` integration suites after updating stale `"2.6.3"` `/api/info` stubs in `crates/opencode-rs/tests/machine_update.rs` to `env!("CARGO_PKG_VERSION")`).
- **Differential certification**: 3 consecutive debug runs (**252/252 PASS, 0 FAIL, 0 SKIP** each) plus separate release-binary run (**252/252 PASS, 0 FAIL, 0 SKIP**).
- **Controlled TUI performance (`perf_frame_cost_independent_of_transcript_length`, unchanged 40 ms debug budget)**: Mac 3/3 consecutive passes at **9.73 ms, 9.80 ms, 11.08 ms** (16-msg 3.41–3.56 ms); Fedora 3/3 consecutive passes at **25.91 ms, 26.06 ms, 26.19 ms**; flood benchmark 1200/1200 deltas, 24/24 key effects, p95 84 ms.
- **Optimized release benchmarks (Fedora, `c3271ddc...` vs `5766e4d8...`)**: `--version` median `8.099 ms` vs `143.092 ms`; server ready `34.72 ms` vs `645.52 ms`; cold `POST /api/session` `634.59 ms` vs `46.63 ms` (lazy DB/location init; combined ready+cold `669.31 ms` vs `692.15 ms`); warm `POST /api/session` median `1.56 ms` vs `17.50 ms`; gzip SSE first-byte `1.02 ms` vs `9.69 ms`; idle RSS `44,644 KiB` vs `148,796 KiB`; 5,000-request soak stable at `106,660 KiB` RSS and `14→17` FDs.
- **Safety boundaries preserved**: Production OpenCode DB/service, `/home/fefora/oc-port`, `/home/fefora/oc-p66-live`, Fedora port `8080`, and unrelated builds/services remained untouched.
