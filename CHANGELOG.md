# Changelog

The application version is `<upstream-compat>-rs.<n>`; only the `rs.` counter moves for routine releases.

## v2.6.7-rs.2 (2026-12-25)

Signed OpenCode Rust release v2.6.7-rs.2 (compatibility target 2.6.7).

- Avoid unnecessary model catalog loading during cold sessions: skip console catalog refresh when no API key, models path, or stored OpenCode credential is present, check cached `ModelsDev` state before decoding the bundled snapshot, and fall back to static local provider environment variables when `OPENCODE_MODELS_PATH` is unset.
- Reduced Fedora Fat-LTO release cold-session latency from 329.88 ms to 40.47 ms (-87.73%), combined startup + cold session from 356.45 ms to 67.84 ms (-80.97%), idle RSS from 72,944 KiB to 44,176 KiB (-39.44%), and post-idle RSS from 128,024 KiB to 61,240 KiB (-52.17%) with no concurrent throughput regression.
- Make OAuth and websearch differential test fixtures deterministic (plain HTTP/1.1 handler for wrapped MITM `TLSSocket` connections).
- Expand signed upgrade matrix coverage to verify `v2.6.3-rs.2` through `v2.6.3-rs.5` and `v2.6.7-rs.1` upgrading to `v2.6.7-rs.2`.

## v2.6.3-rs.5 (2026-12-22)

Signed OpenCode Rust release v2.6.3-rs.5 (compatibility target 2.6.3).

- docs(release): add Phase 62 production readiness report and benchmarks
- docs(parity): record Phase 61 production-key updater and TUI/tool certification
- docs(parity): record Phase 60 Bun IPC, mock-LLM TUI, and updater certification
- chore(parity): align @opencode/codemode to 2.6.3 and add media HTTP tests
- docs(parity): record 747/747 differential sweep and Fedora PTY matrix
- fix(parity): add persistent variant to gpt-6.3-astra and transcription tests

## v2.6.3-rs.4 (2026-12-22)

Signed OpenCode Rust release v2.6.3-rs.4 (compatibility target 2.6.3).

- Fix Windows CI and validate release packaging (#3)
- docs: clarify release recovery evidence (#6)
- docs: record v2.6.3-rs.3 release evidence (#5)
- Wait for npm package visibility before release smoke tests (#4)
- docs: align release automation guide with current auth and gates (#2)

## v2.6.3-rs.3 (2026-12-20)

Signed OpenCode Rust release v2.6.3-rs.3 (compatibility target 2.6.3).

- Add explicit resume_version to release orchestrator
- Poll for descendant death in shell shutdown test; dual distribution tokens
- Fix Homebrew Core template audit findings
- Scope CI concurrency by workflow and cancel only PR runs
- Update Homebrew Core submission status
- Wire source site copy to releases/latest.json
- Fix release orchestrator permissions and remove bisect workflow
- bisect: restore production call with contents:write [skip ci]
- bisect: drop production call [skip ci]
- bisect: temporary copy of release.yml [skip ci]
- Add reviewed gitleaks baseline entry for release public key
- Add one-trigger release orchestration with smoke-gated distribution
- Make updater ownership-safe across CLI, TUI, and background checks
- Connect protected production release to reusable distribution workflow
- Make distribution reruns npm-safe and test signed release gates
- Prepare signed-release distribution workflow for npm tap and website
- Document installation-aware upgrade ownership
- Persist npm or Bun ownership for direct CLI launches
- Prevent TUI updater from overwriting package-managed installations
- Use package-manager-owned upgrades with confirmation and error reporting
- Fix npm publish tag and document live installation gate
- Keep Homebrew source worker builds inside formula buildpath
- Reject unsupported npm native installer architectures
- Pin npm native downloads to package version
- Document isolated npm and Bun validation and release readiness checks
