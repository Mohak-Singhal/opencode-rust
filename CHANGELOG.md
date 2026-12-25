# Changelog

The application version is `<upstream-compat>-rs.<n>`; only the `rs.` counter moves for routine releases.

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
