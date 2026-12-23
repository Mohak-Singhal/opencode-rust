# OpenCode v2.6.7 — Phase 70 Final Closure

- **Date**: 2026-12-22
- **Final Verdict**: **PARTIAL — PARITY GAPS REMAIN**

## 1. Exact Upstream & Rust Commits

- **Pinned upstream target**: `anomalyco/opencode v2.6.7` (`e78283a2217c8c7501c5b45a4687ab1781f8e8c2`)
- **Frozen `v2.6.3` baseline**: `b07929d267e96edc8aa85fa8fd6e753fe349a26a` (local annotated tag `v2.6.3-p68-baseline`, preserved untouched)
- **Active wave-1 branch**: `parity/opencode-v2.6.7-wave1`
- **Code commits added in Phase 70**:
  - `6476571`: align version to `2.6.7` / `2.6.7-rs.1`, return `404 (0 B)` from `experimental_secret_*` handlers, add `resolving` startup gating (`#71459`) in `oc-tui`
  - `09512f6`: `rustfmt` `session_fork` spawn closure in `crates/oc-tui/src/app/events.rs`

## 2. Binary Checksums (Fedora `ssh fedora-ts`)

| Binary | Path | Size | SHA-256 | Build Profile |
|---|---|---|---|---|
| Upstream `v2.6.7` | `/home/fefora/oc-ref-267/packages/cli/dist/cli-linux-x64/bin/opencode` | `250,820,784 B` (`240 MB`) | `5766e4d8450e53778d3c6225d51e34a19c88177136378c005c2533be6fcc071a` | `--single --skip-install --skip-web-ui` |
| Rust `opencode-rs` (Phase 70) | `/home/fefora/oc-p66/target/release/opencode-rs` | `297,543,408 B` (`284 MB`) | `cf635ac2b4a9fc252527fb6229ec78e88472839171b0e42d0eb3818ff9717b8f` | `release`, `CARGO_PROFILE_RELEASE_LTO=off`, `codegen-units=16`, `strip=true` (`18m 50s`, `JOBS=1`) |
| Rust `opencode-rs` (Phase 69 ref) | (replaced) | `116,751,688 B` (`112 MB`) | `8cc34521c8cd1d56cb88946dcda67ab48987d4d281546c0fbafb5a534bd74b90` | `release`, `lto = "fat"`, `codegen-units = 1`, `strip = true` (`29m 09s`) |

## 3. Version Metadata Verification (Phase 70B)

- `Cargo.toml:24`: updated `version = "2.6.3"` → `"2.6.7"` (propagates via `CARGO_PKG_VERSION` to `oc-util/src/version.rs` and `oc-core/src/codemode/repl/util.rs`).
- `crates/opencode-rs/src/release/version.rs:129`: updated `APP_VERSION` from `"2.6.3-rs.4"` → `"2.6.7-rs.1"`.
- `crates/oc-codemode/bun-worker/package.json:6`: updated `"@opencode/codemode": "2.6.3"` → `"2.6.7"`.
- `crates/opencode-rs/src/cli/spec/root.rs:86`: updated help example to `2.6.7-rs.1`.
- Regression test `release::version::tests::v267_compat_and_app_version_aligned`: **1/1 PASS** (`0.02s`) on Fedora.
- Live `--version`: `opencode-rs v20261222.171630+19c83ae (opencode 2.6.7)`.

## 4. Exact `/api/info` Response Comparison (Phase 70C)

- **Upstream `v2.6.7` (`178 B`, `200 OK` ×3)**:
  `{"version":"0.0.0-detached-202612221544","pid":249151,"hostname":"fedora","urls":["http://127.0.0.1:41029"],"paths":{"tmp":"/tmp/opencode"},"capabilities":{"persistentPty":true}}`
- **Rust `opencode-rs` (`156 B`, `200 OK` ×3)**:
  `{"version":"2.6.7","pid":249166,"hostname":"fedora","urls":["http://127.0.0.1:58689"],"paths":{"tmp":"/tmp/opencode"},"capabilities":{"persistentPty":true}}`
- **Unauthenticated `GET /api/info`**: `401` on both ×3.
- **Exact key order, field names, types, paths, and capability flags match 100%**. The 22-byte length difference is strictly `"0.0.0-detached-202612221544"` (27 chars) vs `"2.6.7"` (5 chars).

## 5. Deprecated `env-secret` Route Audit (Phase 70D)

- Upstream `/home/fefora/oc-ref-267` has zero matches for `env-secret` / `envSecret` / `experimental.secret`.
- Updated `crates/oc-backend/src/backend/experimental_api.rs` so `experimental_secret_list`, `experimental_secret_set`, and `experimental_secret_remove` return `Err(ApiError::Empty(StatusCode::NOT_FOUND))`.
- Live negative test results (`/tmp/p70_cert_bench.json` + diagnostic probe):
  - `GET /api/experimental/secret` → **`404 (0 B)`** on both (**PASS** ×3)
  - `PUT /api/experimental/secret/FOO` → **`404 (0 B)`** on both (**PASS**)
  - `DELETE /api/experimental/secret/FOO` → **`404 (0 B)`** on both (**PASS** ×3)
  - `GET /api/experimental/env-secret` → **`404 (0 B)`** on both (**PASS** ×3)
  - **Remaining gap**: `PUT /api/experimental/secret` hits generated payload validation in `crates/oc-server/src/generated.rs` **before** calling `experimental_secret_set`, returning `400 InvalidRequestError` on missing `name` (`88 B`) instead of `404 (0 B)`.

## 6. Session Creation Performance Profile (Phase 70E)

Measured across isolated temp servers on Fedora (`/tmp/p70_cert_bench.json`):

| Metric | Upstream `v2.6.7` | Rust `opencode-rs` (Phase 70 `LTO=off`) | Phase 69 Rust (`lto="fat"`) |
|---|---|---|---|
| CLI `--version` median / p95 (`n=10`) | `118.35 / 125.52 ms` | **`9.02 / 10.71 ms`** | **`7.19 / 9.49 ms`** |
| CLI `--help` median / p95 (`n=10`) | `119.94 / 136.85 ms` | **`11.26 / 11.55 ms`** | **`7.32 / 9.53 ms`** |
| Server ready (Runs 1–3) | `380.58 / 379.67 / 365.23 ms` | **`28.01 / 27.68 / 27.88 ms`** | **`103.1 / 103.5 / 103.9 ms`** |
| Idle RSS (Runs 1–3) | `150.32 / 149.93 / 149.03 MB` | **`57.71 / 56.26 / 56.79 MB`** | **`84.1 / 88.1 / 87.4 MB`** |
| Cold `POST /api/session` (`n=8`, min/med/p95/max) | `13.32 / 29.56 / 32.58 / 32.58 ms` | `547.03 / 569.68 / 588.15 / 588.15 ms` | `237.44–254.65 ms` (3 runs) |
| Warm `POST /api/session` median / p95 (`n=5` ×3) | `7.08–7.34 / 8.58–9.19 ms` | **`1.07–1.64 / 1.33–1.80 ms`** | n/a |
| `GET /api/event` gzip SSE first chunk | `5.50–7.10 ms` (`134–136 B`) | **`0.73–0.95 ms`** (`132–135 B`) | **`0.62–1.03 ms`** (`133–136 B`) |

- **Root cause**: Rust defers SQLite/location initialization until the first `POST /api/session` (explaining the 28 ms listen vs 375 ms upstream), whereas upstream initializes eagerly before serving. Warm `POST /api/session` in Rust is **4.4–6.8× faster** than upstream.

## 7. TUI Continue Overlay Parity (`#71459`, Phase 70F)

- Upstream `packages/tui/src/app.tsx` gates tab strip/rail and main route mounting behind `resolving` until `--continue` or `--session --fork` completes.
- Implemented matching `pub resolving: bool` state in `crates/oc-tui/src/app/mod.rs`, gated `tabs_available_base()` (`tabs.rs`) and main route rendering (`view.rs`), and cleared `resolving = false` in all branches of `post_mount()` (`events.rs`).
- Verified compilation via `cargo check -p oc-tui` and isolated Fedora PTY `--continue` probe (`alt_screen: true`, `exited_cleanly: true`, `280 B` vs upstream `7,349 B`).

## 8. Differential Test Counts (3× Consecutive Runs)

- Upstream `v2.6.7`: **17/17 checks PASS** ×3 (`all_pass: true`).
- Rust `opencode-rs`: **17/18 checks PASS** ×3 (only `secret_put_secret_404` failed due to generated schema validator returning `400` before the handler).

## 9. Security & Regression Results

- `cargo check -p oc-backend -p oc-tui`: **PASS** (2 `dead_code` warnings on uncalled `env_secret.rs` inherent methods).
- `cargo test -p opencode-rs release::version::tests`: **1/1 PASS** (`0.02s`).
- `cargo fmt --check`: flagged pre-existing formatting diffs in untouched Wave-1 files (`crates/oc-tools/src/tool_output.rs`, `crates/oc-tui/src/app/commands/dialogs.rs`).
- Boundaries preserved: `/home/fefora/oc-port`, Mac `D crates/oc-plugin/host/dist/host.js`, port `127.0.0.1:8080`, `v2.6.3-p68-baseline`, no pushes/merges/releases, no paid API calls, no Windows tests.

## 10. Remaining Gaps

1. Remove the three `experimental_secret_*` routes from `crates/oc-server/src/generated.rs` (and dead methods in `crates/oc-backend/src/backend/env_secret.rs`) so `PUT /api/experimental/secret` returns `404 (0 B)` even before payload validation.
2. Optional: restore `lto = "fat"` release build for final artifact size (`112 MB` vs `284 MB`) and evaluate eager background DB/location warm-up if cold first `POST /api/session` latency is prioritized over 28 ms listen time.
3. Optional: run `cargo fmt` on the pre-existing Wave-1 diffs (`tool_output.rs`, `dialogs.rs`).
4. `#73679` desktop GUI bundles (`plugin.gui` `include=files`/`revision`): not applicable to current stub.


## Phase 71 Superseding Status (2026-12-23)

The route-level secret regression has been closed in the current uncommitted worktree: obsolete secret operations and schemas were removed from the API contract/generated surface, backend secret route adapters were removed, and a router regression asserts absence from both contract and dispatch. `job.cancel` now exposes upstream's optional `quiet=true|false` query parameter. See `V267_COMPLETE_PARITY_MATRIX.md` for the larger Phase 71 audit. Final differential recertification is pending; the verdict remains **PARTIAL — PARITY GAPS REMAIN**.

## Phase 72 Superseding Evidence

Three 252-case runs completed at 251 pass and one upstream OAuth setup failure each (port 8080 occupied); zero-failure acceptance therefore remains open. The Rust TUI suite passed 709 tests with 5 ignored, and a focused test plus live PTY comparison verified the final selected-row marker correction. See the Phase 72 sections in the differential and parity matrix reports. This closure does not certify 100% parity.

## Phase 76 Superseding Tool Evidence (2026-12-23)

Rust's Code Mode shell result now separates the default-capped model preview from the structured result, which can read to upstream's 1 MiB cap; a real 70 KiB shell fixture verified capped model content, expanded result with `truncated: false`, and direct-call `fullOutputPath` behavior. A `read(limit: 0)` validation-order mismatch was corrected, and the stale `request_secret` registry expectation was reconciled against its absence in exact upstream v2.6.7 source. Full `oc-tools` tests passed 340/340. No complete differential rerun or final parity certification is claimed.
