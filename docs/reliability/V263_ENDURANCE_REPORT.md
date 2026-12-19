# OpenCode Rust v2.6.3 — Endurance Report

- **Repository**: `/Users/mohaksinghal/Documents/GitHub/opencode-rust`
- **Source commit (Mac)**: `055e65c` (Phase 6 transferred) / base `1c108cc`
- **Application version**: `opencode-rs v20261219.110856+1c108cc (opencode 2.6.3)`
- **Binary (Mac)**: `/Users/mohaksinghal/Documents/GitHub/opencode-rust/target/debug/opencode-rs`
- **Binary SHA-256 (Mac)**: `baeefc4b05fc22ec82aa8426948627a0daa91ac60fb46257e86d2b5d74a4d71e`
- **Binary (Fedora)**: `/home/fefora/oc-port/target/debug/opencode-rs`
- **Binary SHA-256 (Fedora)**: `237226829524bd35b53cf50dac75c8682bc347bf73c2257ed79f001ba46c7b4f`
- **Rust toolchain**: `rustc 1.100.0`, `cargo 1.100.0`
- **Date**: `2026-12-19`

## Machine details

### Mac (Apple Silicon M1)
- OS: macOS 15.6.1 (Build 24G90)
- CPU: Apple Silicon M1
- RAM: 8 GiB
- Swap: 8 GiB

### Fedora (AMD Ryzen 5 4500U)
- OS: Fedora Linux 45, kernel 7.2.11-300.fc45.x86_64
- CPU: AMD Ryzen 5 4500U (6 cores)
- RAM: 7.0 GiB

## Lifecycle testing

### Mac
Command: isolated 100-cycle loop (`run --archived` + `session list`).
Result: **PASS=100, FAIL=0, duration=656s**.

### Fedora
Result: **PASS=100, FAIL=0**.

## Endurance soaks

### Mac idle soak (2 hours)
- Server PID: 88129 (port 49993)
- Monitor: 240 samples @ 30s
- RSS: min 7664 KB, max 51328 KB, avg 22796 KB
- CPU: ~0.0% steady
- Threads: 12
- Result: **PASS**, no sustained growth; RSS stable ~17–22 MB steady state.

### Mac active soak (2 hours)
- 895 create/resume cycles, 0 failures.
- Result: **PASS**.

## Memory-growth analysis

- RSS stabilized after startup; no unbounded growth over 2 hours.
- Old pre-Phase-6 binary exhibited CPU spin after long run; replaced with rebuilt binary (sha baeef...), stable.

## Limitations

- Fedora 2-hour soaks not run (only 100-cycle lifecycle).
- Clippy perf test flaky under load (see acceptance).
