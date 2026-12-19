# Pre-push audit (2026-12-18)

**Status: NOT CLEARED FOR PUBLIC PUSH. No push performed.**

## Verified
- Local Git repository has no configured remote (at initial inspection).
- Git history scan: `gitleaks git --redact --report-format json --report-path /tmp/opencode-gitleaks-history.json .` scanned 494 commits, approximately 79.39 MB, and reported eight findings. The repository contains 526 commits; do not interpret the scanner's 494-commit count as proof every reachable commit was analyzed.
- Findings: two generic-api-key detections in WebSocket handshake test/source; six private-key detections in `oc-util` tests/source, `oc-ai` Gemini ADC tests, `oc-tunnel` CSR code, and `scripts/differential/fixtures/mitm/server-key.pem`. The WebSocket value is an RFC-style test handshake; most private-key matches are PEM delimiters or test data. The committed MITM fixture is explicitly loaded by `scripts/differential/run.mjs` for an isolated Tavily HTTPS proxy test. No real credential has been confirmed; no blanket history clearance is claimed.
- `cargo fmt --all -- --check` passed on macOS after formatting changes.
- `git diff --check` passed.
- `node scripts/parity-inventory.mjs` passed: 217 operations, 216/216 backend methods, 0 stubs.
- `python3 crates/oc-server/codegen/gen.py --check` passed with `/opt/homebrew/bin` in PATH.
- `node scripts/differential/run.mjs --selftest` passed.
- README compatibility reference updated from 2.5.1 to 2.6.3.
- MIT and upstream MIT license files exist; bundled assets and distribution attribution have not received exhaustive licensing review.

## Blockers and limitations
- macOS `cargo check` encountered SSD-backed I/O errors and SIGBUS while compiling `syn`; not a confirmed Rust source failure. Avoid concurrent heavy builds and validate disk/cache health before retrying.
- Fedora `/home/fefora/oc-port` has Rust 1.100.0 and a `cargo check --workspace --locked` build was in progress, but is an older source copy, not the current Mac working tree. A separate Cargo build was also running on Fedora; coordinate to avoid contention.
- Full macOS tests, strict Clippy, complete differential rerun, GitHub-hosted CI and release workflow validation remain pending.
- Gitleaks current-tree scan was in progress at last inspection.
- The repository has no GitHub remote, so CI workflows have not been verified on GitHub.

## Final audit update (2026-12-18/19) — see FINAL_PRE_PUSH_REPORT.md
- Gitleaks full-history rescan with baseline: **pass, 0 new findings** (details above, §Reviewed).
- Fedora isolated copy `/home/fefora/oc-prepush-263` (sha256 manifest 2653/2653 OK):
  fmt ✅, check ✅, clippy `-D warnings` ✅, parity/codegen/differential-selftest ✅.
  Tests: **2478 passed, 0 failed, 7 ignored** composite across the full-suite run and a
  targeted completion run (`shell_shutdown` + doc-tests), after fixing 2 stale `oc-tools`
  test expectations from `f731ca0` and installing the `bun-worker` deps precondition.
  Two external environment incidents on the shared Fedora box (target dirs deleted by
  another process; `earlyoom` SIGTERM of `rustc`) interrupted single-run completeness —
  no code failed because of them. Details in `FINAL_PRE_PUSH_REPORT.md` §5.
- macOS builds: **NOT TESTED** in this audit (user instruction: Fedora only; a partial
  Mac `cargo check` was stopped with no errors observed). External SSD remains 95% full.
- CI: added checksum-pinned Gitleaks job with documented baseline policy; differential
  workflow pinned to exact upstream commit. Workflows audited, **not executed on GitHub**
  (no remote exists).

## Required before public publication
1. Review and document all eight history-scan findings, especially the MITM private key; rotate anything actually used beyond test fixtures.
2. Finish current-tree scan and licensing/asset attribution review.
3. Resolve build storage instability, verify the exact current Mac tree on Fedora, and run required test and Clippy gates.
4. Verify CI workflow behavior on GitHub after authorized repository creation.

Do not push, publish, force-push, rewrite history, or delete caches as part of this audit without separate authorization.

## Reviewed security findings and reproducible scanning

Gitleaks 8.30.1 found eight historical detections. The reviewed baseline `.gitleaks-baseline.json` is the **redacted original report**, preserving exact finding identity; it does not contain unredacted secret values. This baseline is not a claim that every possible credential has been found. The known findings are:

- WebSocket `client/tests.rs` and `client.rs`: example WebSocket handshake `key` values, not service API tokens.
- `oc-util/src/client_key/tests.rs` and `client_key.rs`: PEM-format parser test strings and format markers.
- `oc-ai/src/protocols/gemini/adc.rs` (two): embedded cryptographic parsing test vectors.
- `oc-tunnel/src/csr.rs`: PEM delimiter in certificate-generation code.
- `scripts/differential/fixtures/mitm/server-key.pem`: committed private key for the deterministic local differential TLS interception test; paired with the self-signed `opencode-differential-mitm-ca` fixture and `api.tavily.com` test leaf certificate. **Treat as public and untrusted. Never use this key or CA in production or install the CA in a system trust store.**

For repeatable history scanning (new findings must fail), run:

```sh
gitleaks git --baseline-path .gitleaks-baseline.json --redact .
```

The baseline has been checked against the historical MITM fixture commit: a scan of that commit with the baseline returns exit 0, while the same scan without it returns the expected private-key finding.

**Completed 2026-12-18 (this audit):** full-history rescan with the baseline — `gitleaks git --baseline-path .gitleaks-baseline.json --redact --report-format json --report-path /tmp/opencode-final-gitleaks.json .` (Gitleaks 8.30.1) — scanned 494 commits / ~79.39 MB and reported **no new findings (exit 0, report `[]`)**. HEAD is reachable from 511 commits (480 non-merge + 31 merges); `git fsck --unreachable` reports 0 unreachable objects, so the 494 figure corresponds to gitleaks' commit walk (merge commits contribute no independent patch) — no reachable non-merge history is unaccounted for. The baseline contains exactly the eight reviewed findings above and disables no rule and no path. The differential MITM key was independently verified test-only: key matches the fixture leaf certificate, the proxy binds only `127.0.0.1` on an ephemeral port, intercepts only `api.tavily.com:443`, and the fixture CA is trusted only via per-child `NODE_EXTRA_CA_CERTS` in `scripts/differential/run.mjs` — never a system trust store. Treat the committed key/CA as public; do not reuse them anywhere else.

## Google OAuth push-protection remediation (2026-12-19)

GitHub push protection identified an embedded Google OAuth Client ID and Client Secret in the historical Google AI Plan flow (original commit `de084261`). The active flow now requires `OPENCODE_GOOGLE_OAUTH_CLIENT_ID` and optionally `OPENCODE_GOOGLE_OAUTH_CLIENT_SECRET` from the environment; no third-party application credentials are distributed in source. The Google OAuth client owner must revoke/rotate the previously exposed secret as appropriate. A verified full-history backup was saved **outside this repository** on the external WD-SN770 SSD before the targeted history rewrite. `git-filter-repo --replace-text` redacted both detected values across the rewritten reachable history, and the eight reviewed Gitleaks baseline fingerprints were remapped to rewritten commits. Both original values returned zero matches in `git log --all -S` after rewriting. Commit hashes changed, so old report commit IDs are historical references, not current HEADs. The full post-rewrite Gitleaks scan and actual GitHub push-protection outcome still require verification. Do not push before confirming the scan.

## Installer public verification keys (2026-12-19)

Two further Gitleaks `generic-api-key` detections were reviewed in commits `83fb8ac` (`install.sh:15`) and `7c8eb45` (`packaging/npm/install.sh:15`). Both are the **same pinned 32-byte Ed25519 PUBLIC verification key** in hex, required to authenticate signed GitHub Releases. The private signing seed is not present in these files. These are false-positive secret classifications, not leaked credentials. The baseline contains only the two exact historical finding fingerprints, not a generic key-pattern or file exemption. Keep scanning all new commits; investigate any additional findings individually.
