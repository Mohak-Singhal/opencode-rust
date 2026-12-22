# OpenCode v2.6.3 Real-World Validation (Fedora Only)

- **Pinned Upstream Target**: `v2.6.3` (`af61279cc079a90a911258eea4d20790a4ad2ac7`)
- **Rust Commit Evaluated**: `616d1df` (`main`, synced to `fedora-ts:/home/fefora/oc-port`)
- **Binary Evaluated**: `target/debug/opencode-rs` (`sha256: 1f487ba5ab2160536bdbc182871572db285bd1aa626f2a7f22aeb9e5748de992`)
- **Date**: `2026-12-22`
- **Scope**: Fedora Linux (`ssh fedora-ts`) only; Windows testing and release publication excluded.

## Interactive TUI Side-by-Side PTY Matrix (`mini --standalone`)

Both binaries ran inside isolated `HOME` / `XDG_*` temp dirs at `120×40` → `80×24` → `160×50` with DSR `\x1b[6n` → `\x1b[1;1R` handshake:

| Check | Upstream `v2.6.3` | Rust `opencode-rs` | Result |
| --- | --- | --- | --- |
| Boot (`>200` B) | `True` (`3435` B) | `True` (`2534` B) | **PASS** |
| Clear prompt (`Ctrl+C`) | `True` | `True` | **PASS** |
| Slash command menu (`/`) | `True` | `True` | **PASS** |
| Menu dialog (`Ctrl+P`) | `True` | `True` | **PASS** |
| Resize `80×24` (`SIGWINCH`) | `1802` B | `916` B | **PASS** |
| Resize `160×50` (`SIGWINCH`) | `2396` B | `2153` B | **PASS** |
| Exit prompt (`Ctrl+C`) | `True` | `True` | **PASS** |
| Double `Ctrl+C` natural exit | `True` (`rc=0`, `0.67s`) | `True` (`rc=0`, `2.17s` typed-cleared / `2.69s` empty) | **PASS** |

Note: An earlier probe sent only 2 `\x03` presses *after* typing text (1st cleared the prompt, 2nd armed `"Press ctrl+c again to exit"`) and waited `0.8s` before `SIGTERM`. With the proper sequence (empty or cleared prompt + 2 `\x03` presses + wait), Rust exits naturally with `rc=0`.

## CLI, Code Mode, Speech/Transcription & Update Checks (Fedora)

- **CLI `--help`**: exact match across all **18 subcommands**, **6 flags**, and **6 global flags**.
- **`opencode-rs session list`** (isolated temp `HOME`): `rc=0`.
- **`opencode-rs upgrade --check`** (isolated temp `HOME`): `rc=0`, detected `2.6.3-rs.3`, reported signature asset present without pinned key in debug build, classified binary as local/source build (not auto-updatable).
- **`oc-codemode --lib`**: **61 passed, 0 failed** (`0.04s`); `bun-worker/worker.ts` imports `{ CodeMode, Extension, Namespace, Tool }`, matching all 4 namespaces exported by upstream `packages/codemode/src/index.ts`.
- **`oc-ai --lib`**: `transcription::tests` **5 passed, 0 failed**; `speech::tests` **3 passed, 0 failed**. Live paid-provider speech/transcription calls remain **NOT TESTED**.
- **Updater security tests**: `release::security_tests` **6 passed, 0 failed**; `commands::upgrade::tests` **5 passed, 0 failed**.
- **LSP**: upstream `v2.6.3` has no live LSP runner or `rust-analyzer` integration — only `config/lsp.ts` and `lsp-event.ts` (`lsp.updated`), both matched in Rust.
