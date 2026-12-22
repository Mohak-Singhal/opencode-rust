# OpenCode v2.6.3 Differential Report

- **Pinned Upstream Target**: `v2.6.3` (`af61279cc079a90a911258eea4d20790a4ad2ac7`)
- **Rust Commit Evaluated**: `616d1df` (`main`, synced to `fedora-ts:/home/fefora/oc-port`)
- **Binary Evaluated**: `target/debug/opencode-rs` (`sha256: 1f487ba5ab2160536bdbc182871572db285bd1aa626f2a7f22aeb9e5748de992`)
- **Corpus Size**: `249` JSON cases (`scripts/differential/corpus/`)
- **Environment**: Fedora Linux 45 (`Linux fedora 7.3.9-300.fc45.x86_64`), isolated loopback network namespace (`unshare -r -n sh -c "ip link set lo up && ..."`), `OPENCODE_PTY_BIN=/home/fefora/.cache/opencode/bin/opencode-pty/0.6.0-3a781ac5ff8bc189/opencode-pty`
- **Date**: `2026-12-22`

## 1. Host-Network vs Isolated-Namespace Diagnosis

- In the initial host-network run on `16d6d05`, 3 cases failed:
  - `model-default` & `model-list`: real parity defect (`persistent` variant missing on `gpt-6.3-astra`), fixed in `616d1df`.
  - `zz-oauth-gitlab-complete`: environmental port conflict (`127.0.0.1:8080` occupied by unrelated host `python3` pid `1086`, left completely untouched).
- In the isolated loopback network namespace (`unshare -r -n`), port `8080` is free while leaving host services untouched; **all 249/249 cases pass**.

## 2. Three Consecutive Uninterrupted Live Differential Runs — 747 / 747 PASS

| Run | Start (IST) | End (IST) | Passed | Failed | Skipped | Exit | Result |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Run 1 | `2026-12-22T14:09:03+05:30` | `2026-12-22T14:10:24+05:30` | **249** | **0** | **0** | `0` | **PASS** |
| Run 2 | `2026-12-22T14:10:24+05:30` | `2026-12-22T14:11:46+05:30` | **249** | **0** | **0** | `0` | **PASS** |
| Run 3 | `2026-12-22T14:11:46+05:30` | `2026-12-22T14:13:12+05:30` | **249** | **0** | **0** | `0` | **PASS** |

- **Total executions**: `747` (`3 × 249`)
- **Passed**: `747`
- **Failed**: `0`
- **Skipped**: `0`
- **Flaky**: `0`
- **Logs (Fedora)**: `/tmp/oc-747-summary.log`, `/tmp/oc-747-run1.log`, `/tmp/oc-747-run2.log`, `/tmp/oc-747-run3.log`
