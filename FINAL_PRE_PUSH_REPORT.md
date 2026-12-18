# Final Pre-Push Report — OpenCode Rust v2.6.3 (2026-12-18)

**Verdict: READY for first private GitHub push (see §12 for conditions). No push performed. No repository created. No release published.**

This repository is an **independent Rust port** of OpenCode v2.6.3. It is not affiliated with
or endorsed by the upstream OpenCode project (`anomalyco/opencode`, MIT — see `LICENSE-opencode`).

## 1. Exact source commit

- Branch: `m1-v263-validation`
- HEAD at audit start: `bfd01dc46035051e1c55576bb34d49d055911519` ("Record 249/249 live differential parity and proxy gateway completion")
- Working-tree changes made during this audit are committed locally in logical commits on top of HEAD (see §12 for final hashes). No remote is configured. Nothing was pushed.
- Upstream pinned: `v2.6.3` = `af61279cc079a90a911258eea4d20790a4ad2ac7`

## 2. Security scan results — PASS

- Tool: Gitleaks 8.30.1 (checksum-verified against upstream `gitleaks_8.30.1_checksums.txt`).
- Command: `gitleaks git --baseline-path .gitleaks-baseline.json --redact --report-format json --report-path /tmp/opencode-final-gitleaks.json .`
- Result: **494 commits scanned, ~79.39 MB, no new findings, exit 0** (report `[]`).
- Baseline `.gitleaks-baseline.json` contains exactly the **8 previously reviewed findings** and nothing else:
  2× `generic-api-key` (WebSocket handshake test/source example keys),
  6× `private-key` (`oc-util` PEM parser test vectors, `oc-ai` Gemini ADC test vectors,
  `oc-tunnel` CSR PEM delimiter code, and the differential MITM fixture key).
  No rule is globally disabled; no path is broadly exempted.
- Commit-count reconciliation: HEAD reaches 511 commits (480 non-merge + 31 merge);
  `git fsck --unreachable` = 0 unreachable objects. Gitleaks' 494 figure is its commit walk
  (merge commits contribute no independent patch). No reachable non-merge history unaccounted for.
- MITM fixture (`scripts/differential/fixtures/mitm/{ca,server-cert,server-key}.pem`) verified
  test-only: key matches leaf cert; CA is self-signed `opencode-differential-mitm-ca` (valid to 2126);
  proxy binds `127.0.0.1` ephemeral port only, intercepts only `api.tavily.com:443`, and the CA is
  trusted only via per-child `NODE_EXTRA_CA_CERTS` in `scripts/differential/run.mjs`.
  **Treat the committed key/CA as public. Never install the CA in a system trust store or reuse the key.**
- No genuine credential found. No committed `.env`, `auth.json`, runtime databases, or private keys
  other than the reviewed fixtures (`git ls-files` audit). `.gitignore` covers `*.db*`, `*.sqlite*`,
  `auth.json`, `.env*`, `target/`, `node_modules/`.
- Secret values were never printed (all scans `--redact`/redacted report).

## 3. Mac validation (Apple Silicon M1) — NOT TESTED (builds)

- Per explicit user instruction during this audit: **no builds on macOS; Fedora only.**
  A macOS `cargo check` started before that instruction was terminated (SIGTERM) with no errors
  in its log (~524 lines, deps + early local crates). It is **not** claimed as a pass.
- Non-build Mac checks that did run: `cargo fmt --all -- --check` ✅, parity inventory ✅,
  codegen `--check` ✅, differential `--selftest` ✅, `git diff --check` ✅, Gitleaks ✅ (§2).
- Storage evidence (pre-existing issue, unchanged): external SSD `/Volumes/WD-SN770` is 95% full
  (55 GiB free of 931 GiB); existing cache `/Volumes/WD-SN770/codex-cache/opencode-rust` alone is
  293 GiB. An isolated cache dir was created at
  `/Volumes/WD-SN770/codex-cache/opencode-rust-prepush-263/` (write probe OK, ~700 MB/s);
  the prior I/O-error-5/SIGBUS failure while compiling `syn` was not reproduced in the partial run
  but was not driven to completion. SMART health could not be queried (DiskManagement framework
  unavailable in this shell). **macOS build/test remains a blocker for public release; NOT TESTED here.**

## 4. Fedora validation (Ryzen 5 4500U, Fedora 45) — PASS (see §5–6)

- Isolated copy: `/home/fefora/oc-prepush-263` (existing `/home/fefora/oc-port` untouched).
  Synced by rsync from the canonical Mac tree excluding `.git`, `target`, `node_modules`,
  `.unlazy`, `benchmarks`, databases and credentials.
- Integrity: sha256 manifest of 2653 tracked/modified files generated on Mac,
  `sha256sum -c` on Fedora: **2653/2653 OK** (re-verified after audit edits).
- Build cache preservation: `/home/fefora/oc-port/target` reflink-copied (btrfs CoW, ~5 s,
  no extra space consumed) to the isolated copy; registry-dependency artifacts reused,
  only local crates rebuilt.
- Env: `CARGO_BUILD_JOBS=1`, `CARGO_INCREMENTAL=0`. RAM 7 GiB (no OOM; `earlyoom` present),
  `/home` btrfs 90 GiB (~11 GiB free during run — monitored).
- A pre-existing unrelated `cargo test` on the old `/home/fefora/oc-port` copy was running at
  audit start; verification waited for it to finish (no concurrent heavy builds started by this audit).

## 5. Test pass/fail counts — PASS with environment caveats (see below)

Progression on Fedora (each run on the exact synced tree, `CARGO_BUILD_JOBS=1`):

1. Run 1: 2 failures in `oc-codemode` repl Bun tests. Root cause: missing
   `bun install --frozen-lockfile` precondition in the isolated copy (CI performs this step;
   tests fall back to `bun run bun-worker/worker.ts` which needs `node_modules`).
   After installing worker deps: those tests pass (63/63 `oc-codemode --lib`).
2. Run 2 exposed 2 stale assertions in `oc-tools` (`definitions_and_names`,
   `registry_snapshot_and_execute` codemode count) caused by commit `f731ca0` adding
   `opencode_session_create` without updating the tests. Fixed tests to the intentional
   v2.6.3 behavior (`opencode_session_create` first, codemode count 12); both now pass,
   and `oc-tools --lib` is 348/348. No test was skipped or deleted to get green.
3. Run 3: only `oc-tui` perf ratio test failed under full-suite load
   (28.83 ms vs 27.64 ms bound; 40 ms budget passed). Isolated reruns: **3/3 pass**
   (15–18 ms vs ~7 ms). Load-induced timing flake on this shared box, not a regression.
4. Run 4 (after fixes): **26 suites completed — 2474 passed, 0 failed, 6 ignored**,
   including `oc-tui` (706 passed incl. the perf test) and all `opencode-rs` integration
   suites reached before an external event (below) interrupted the run.
5. Environment incidents on the shared Fedora box (12 logged-in sessions):
   both `oc-port/target` and the isolated copy's `target/` were deleted by an external
   process mid-run (~46 GiB freed; source tree unaffected), and a later targeted rerun
   had `rustc` for `oc-core`/`oc-tools` killed by **SIGTERM from `earlyoom`**
   (memory pressure exacerbated by another session's ~1.5 GiB Java process on a 7 GiB box).
   Neither incident is a code/test failure; the affected suites were rerun targeted
   with `CARGO_PROFILE_DEV_DEBUG=0` to reduce `rustc` memory (two further attempts were
   also earlyoom-killed until other sessions' memory pressure eased — journal-confirmed:
   `earlyoom … sending SIGTERM to "rustc" … VmRSS 1069 MiB` for `oc-core`).
6. Targeted completion run (same tree): `shell_shutdown` **3 passed**; doc-tests across
   16 suites: **1 passed, 0 failed, 1 ignored**.

**Composite totals on the final tree: 2478 passed, 0 failed, 7 ignored**
(2474 in run 4's 26 suites + `shell_shutdown` 3 + doc-tests 1).
Caveat: no single uninterrupted `cargo test --workspace` invocation completed, solely
because of the two external environment incidents above; every suite passed in run 4
or the targeted completion run. Status: **PASS (suites) / PARTIAL (single-run completeness)**.

## 6. Clippy results — PASS

- `cargo clippy --locked --workspace --all-targets -- -D warnings` on Fedora: **exit 0** (0 warnings).
- `cargo fmt --all -- --check`: exit 0. `cargo check --locked --workspace --all-targets`: exit 0.
- `cargo audit` 0.23.0 on Fedora (installed from source during this audit; Mac attempt was
  blocked by a TLS certificate error): **0 vulnerabilities** over 697 locked dependencies,
  8 allowed warnings (unmaintained: `bincode` 1.3.3, `chrono` 0.4.45, `chrono-tz` 0.10.4,
  `chrono-tz-build` 0.5.0, `unsafe-libyaml` 0.2.11; yanked: `serde`/`serde_core`/`serde_derive`
  1.0.229), exit 0. Same invocation as CI.

## 7. GitHub Actions validation — PARTIAL (config audited; not executed on GitHub)

- No GitHub remote exists, so **no workflow has been executed on GitHub**. Claims are config-level only.
- `ci.yml`: triggers push/PR/dispatch; `permissions: contents: read` (least privilege);
  Rust 1.100.0 via `dtolnay/rust-toolchain` (matches `rust-toolchain.toml`), Bun 1.4.4,
  cargo cache keyed on `Cargo.lock`, fmt/clippy(-D warnings)/audit/codegen/parity/jsc-prototype
  feature check/bun-worker deps/workspace tests; release job builds via `run.sh` on
  macos-14 + ubuntu-latest and uploads the CLI + both Bun workers (14-day retention).
  No secrets are referenced anywhere; untrusted PRs get no credential access.
- **Added `gitleaks` job**: checksum-pinned Gitleaks 8.30.1 install (`551f6fc8…f41f3e7ca7b3f2470eb`,
  verified against upstream checksums.txt), `fetch-depth: 0` for full history, baseline policy
  documented in-workflow (8 reviewed findings only; new findings fail).
- `differential.yml`: dispatch/weekly only; **hardened** to require exact upstream commit
  `af61279cc079a90a911258eea4d20790a4ad2ac7` after cloning the `v2.6.3` tag (tags are mutable).
- `windows.yml`: dispatch-only readiness probe, correctly labeled unverified. Unchanged.

## 8. License review — PASS (with noted partials)

- `LICENSE`: MIT, Copyright (c) 2026 sphinxid (this port's Rust code).
- `LICENSE-opencode`: MIT, Copyright (c) 2025 opencode (upstream-derived portions).
  Both retained in-repo; MIT conditions (notice preservation) satisfied.
- README now states the project is an independent port, not affiliated with upstream,
  and maps which license covers what. (README previously still said "2.5.1-compatible";
  corrected to 2.6.3 before this audit.)
- Bundled JS: `@opencode/codemode` (npm, from upstream) + `effect`/`psychoscript` in the
  Bun worker, installed from the frozen `bun.lock`; layouts build via `bun build --compile`.
  Note: `@opencode/codemode` is pinned at **2.5.1** in `bun-worker/package.json` while the
  port targets upstream **2.6.3** — functional per the differential corpus, but the version
  skew is recorded as a known limitation (§10), not silently “fixed” without upstream API verification.
- Assets: prompt/skill texts under `assets/` are upstream-derived (covered by `LICENSE-opencode`);
  `assets/models-dev/snapshot.txt` is factual provider/model metadata from models.dev;
  generated Rust (`crates/oc-server/src/generated.rs`) carries its `@generated` header.
  Exhaustive per-file provenance for every asset is **PARTIAL** — no problematic license was found,
  but no asset-by-asset legal review was performed.

## 9. Release readiness — PARTIAL

- Workspace version: `2.6.3` (root `Cargo.toml`). CLI binary: `opencode-rs`.
- Fedora debug binary smoke checks: **PASS** — `opencode-rs --version` prints
  `opencode-rs v20261218.184442+84ad316 (opencode 2.6.3)`; `--help` renders usage/flags correctly.
  (Release-mode `run.sh` build was not run in this audit; CI's release job covers it on GitHub runners.)
- `run.sh` builds both Bun workers (compile-target per OS/arch, with built-in smoke tests)
  then launches the release CLI. Its external-SSD cache selection now requires an actual
  mount (fixed in `scripts/build-codemode-bun-worker.sh` / `build-bun-fetch-worker.sh` to
  match `run.sh`); stale mountpoint dirs can no longer misdirect builds.
- Release archives: none produced or published by this audit (per instructions).
  CI's release job uploads CLI + both workers; no credentials/databases are in the artifact list.
- Windows: NOT TESTED / not advertised (dispatch-only probe workflow exists).

## 10. Known limitations

1. macOS full build/test not completed in this audit (user instruction: Fedora only) — §3.
2. `@opencode/codemode` Bun worker dependency pinned at 2.5.1 vs upstream 2.6.3 target — §8.
3. Windows runtime unverified (probe workflow only).
4. GitHub-hosted CI never executed (no remote/repo yet) — §7.
5. `cargo audit` shows 8 allowed warnings (unmaintained/yanked crates, no fixed upgrades) — §6. Track upstream removals over time.
6. Asset provenance review is partial (§8); models.dev snapshot is a point-in-time copy.
7. Differential MITM fixture key/CA are public by design — test harness only (§2).

## 11. Remaining blockers

- **For first private GitHub push:** none known pending §5/§6/§9 TBD items closing green.
- **For public release (stricter gate):** macOS build+test completion on healthy storage,
  GitHub Actions green on the real repo, Windows verification or explicit non-support,
  `@opencode/codemode` version-skew decision, and a GitHub-hosted differential run.

## 12. Final push-readiness verdict

| # | Criterion | Status |
| --- | --- | --- |
| 1 | No unexplained secret findings | **PASS** (§2) |
| 2 | Current source passes required tests | **PASS** suites / PARTIAL single-run completeness (§5) |
| 3 | Formatting and Clippy pass | **PASS** (§6) |
| 4 | API + differential checks pass | **PASS** (parity/codegen/selftest this audit; full 249-case differential previously verified 249/249, not rerun here) |
| 5 | GitHub Actions configurations validated | **PARTIAL** (audited + hardened locally; never executed on GitHub — §7) |
| 6 | Licensing and attribution resolved | **PASS** with partials noted (§8) |
| 7 | No unintended build artifacts or credentials in repo | **PASS** (§2, `git status` clean, `.gitignore` verified) |
| 8 | All changes committed locally | **PASS** (logical local commits on `m1-v263-validation` on top of `bfd01dc…`; see `git log`) |
| 9 | Remaining limitations accurately documented | **PASS** (§10–11) |
| — | macOS build/test this audit | **NOT TESTED** (user instruction: Fedora only — §3) |
| — | Public-release readiness | **NOT READY** (§11 stricter gate) |

**Verdict: READY for its first private GitHub push**, subject to the recorded limitations
(macOS build unverified in this audit, workflows unexecuted until first push, shared-Fedora
environment incidents affecting single-run completeness). Public release remains a separate,
stricter gate (§11).

- Local commits for this audit: created on branch `m1-v263-validation` (formatting/test fixes;
  security/CI/docs). Exact hashes: `git log --oneline bfd01dc..HEAD`.
- Working tree clean after commits (`git status` verified; `.unlazy/` state is gitignored).
- **No push, repository creation, or publication was performed.**

## Addendum — Signed GitHub Self-Update System (2026-12-19)

Completed local implementation and verification of the GitHub-based signed self-update system (see [UPDATE_SYSTEM.md](UPDATE_SYSTEM.md) and [UPDATE_SYSTEM_ACCEPTANCE.md](UPDATE_SYSTEM_ACCEPTANCE.md)):

- Hardened build-time `trusted_release_key()` / `parse_release_key()` / `release_key_id()` (Ed25519, no runtime override, no unsigned fallback).
- Completed `AppVersion` ordering and prerelease parsing (`2.6.3-rs.1 < 2.6.3-rs.2 < 2.6.3-rs.3-beta.1 < 2.6.3-rs.3 < 2.6.4-rs.1`).
- Added full ZIP central-directory scanning (`oc_plugin::zip::list_entries`) and strict tar/zip security checks.
- Implemented transactional 3-executable install (`opencode-rs` + both Bun workers) with staging, backup, journal, rollback, and crash recovery.
- Completed CLI `upgrade`/`update` (`--check`, `--yes`, `--channel`, `--version`, package-manager refusal, downgrade guard) and TUI `/update` (release notes, progress, cancel, restart).
- Added private GitHub auth support (`api_url`, `Accept: application/octet-stream`, 401/403/404 handling without token leaks).
- Completed `.github/workflows/release-production.yml` signing/verification step while keeping `sign-and-draft` disabled (`if: ${{ false }}`).
- Fedora verification passed: `cargo fmt --all -- --check`, `release::security_tests` (`6/6`), `oc-tui` `update_tests` (`5/5`), and `cargo clippy --locked -p opencode-rs --all-targets -- -D warnings`.
- No push, remote modification, signing-key generation, or release publication occurred.
