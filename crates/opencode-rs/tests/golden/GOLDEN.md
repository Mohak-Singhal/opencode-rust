# Golden fixtures (`upstream-fixtures` feature)

These JSON files are **recordings of the reference implementations**, consumed only by tests
compiled with `--features upstream-fixtures`. They must never be hand-edited or synthesised:
regenerate them with the recorders below and commit the recorder output verbatim.

| Fixture | Recorder | Reference |
|---|---|---|
| `clack_prompts.json` | `clack_prompts.mjs` | `@clack/prompts` 1.0.0-alpha.1 under Bun 1.4.4 (version pinned by upstream `packages/cli` + `packages/ai`), `FORCE_COLOR=1`, piped streams |
| `clack_autocomplete.json` | `clack_autocomplete.mjs` (+ `picker-runner.mjs`) | vanilla `@clack/prompts` autocomplete in-process; the integration picker recorded in a subprocess because it reads the real `process.stdin`/`process.stdout` |
| `wizard.json` | `wizard_record.py` | installed upstream `opencode` binary (2.4.6) driven in a tmux PTY, raw pane output captured with `pipe-pane` |

## Regenerating

```sh
# from a scratch dir on any SSD (recorders write nothing into this repo except stdout):
bun add @clack/prompts@1.0.0-alpha.1 @clack/core@1.0.0-alpha.1 picocolors@1.1.1
cp crates/opencode-rs/tests/golden/{clack_prompts,clack_autocomplete,picker-runner}.mjs <scratch>/
# integration-picker.ts in this directory is a byte-identical copy of upstream
# packages/cli/src/ui/integration-picker.ts (sha256-verified at recording time,
# 1852f9d1ba80ce70e26e7ba7c26fe5322e35826a3c7893b87537cd8dea8f410c); refresh it
# from a new upstream checkout before re-recording the picker cases.
cp crates/opencode-rs/tests/golden/integration-picker.ts <scratch>/
cd <scratch>
FORCE_COLOR=1 bun clack_prompts.mjs     > ../../crates/opencode-rs/tests/golden/clack_prompts.json
FORCE_COLOR=1 bun clack_autocomplete.mjs > ../../crates/opencode-rs/tests/golden/clack_autocomplete.json
python3 ../wizard_record.py             > ../../crates/opencode-rs/tests/golden/wizard.json
cargo test -p opencode-rs --features upstream-fixtures
```

Frame segmentation in the clack recorders is by output quiescence (90 ms): frame 0 is the
bytes written before the first key, frame *i* the bytes after `keys[i-1]`. The wizard recorder
captures one transcript string per case plus cut points described in `wizard_record.py`.

`wizard.json` covers the root Command-select (incl. the upgrade description line) and the
`upgrade` wizard (skip/set-method/set-target/cancel) with no exclusions: `crates/opencode-rs/src/cli/spec.rs`
carries upstream's upgrade/method texts verbatim and has no `--yes` flag (Phase 9, 2026-12-13).
A `failed`-kind case (`machine-add-bad-url-failed`) is recorded.
