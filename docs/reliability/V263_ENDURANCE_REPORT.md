# OpenCode Rust v2.6.3 — Endurance Report

- **Repository**: `/Users/mohaksinghal/Documents/GitHub/opencode-rust`
- **Commit**: `1c108ccc3ab4f7017a4238220959dc802f8220fd`
- **Application version**: `opencode-rs v20261219.110856+1c108cc (opencode 2.6.3)`
- **Binary (Mac)**: `/Volumes/WD-SN770/codex-cache/opencode-rust-prepush-263/build-target/debug/opencode-rs`
- **Binary SHA-256 (Mac)**: `9d1cc2dcbb34b8c6ae9cb8d0e21718e2527aabdbde315c1175ae3392e430256f`
- **Binary (Fedora)**: `/home/fefora/oc-port/target/debug/opencode-rs`
- **Binary SHA-256 (Fedora)**: `237226829524bd35b53cf50dac75c8682bc347bf73c2257ed79f001ba46c7b4f`
- **Rust toolchain**: `rustc 1.100.0 (0ef1bc386 2026-11-09)`, `cargo 1.100.0`
- **Date**: `2026-12-19`

## Machine details

### Mac (Apple Silicon M1)
- OS: macOS 15.6.1 (Build 24G90)
- CPU: Apple Silicon M1
- RAM: 8 GiB (`hw.memsize = 8589934592`)
- Swap: 8 GiB total, ~6.9 GiB used at baseline
- Disk: 228 GiB total, ~17 GiB free on `/`
- Rust: Homebrew `1.100.0`

### Fedora (AMD Ryzen 5 4500U)
- OS: Fedora Linux 45 (KDE Plasma), kernel `7.2.11-300.fc45.x86_64`
- CPU: AMD Ryzen 5 4500U (6 cores)
- RAM: 7.0 GiB
- Disk: 90 GiB total, ~22 GiB free on `/`
- Rust: `rustc 1.100.0 (Fedora 1.100.0-1.fc45)`

## Isolated environment

All runs used isolated `HOME`/`XDG_*` directories under `/tmp` to avoid touching user data:

```
HOME=/tmp/oc-rel-*/home
XDG_DATA_HOME=/tmp/oc-rel-*/data
XDG_CONFIG_HOME=/tmp/oc-rel-*/config
XDG_CACHE_HOME=/tmp/oc-rel-*/cache
XDG_STATE_HOME=/tmp/oc-rel-*/state
```

## Baseline checks

- `cargo fmt --check`: **PASS** (no diff).
- `cargo test --package oc-storage`: **PASS** (12/12).
- `cargo test --package opencode-rs --test restart_kill`: **PASS** (1/1).
- `cargo test --package opencode-rs --test shell_shutdown`: **PASS** (3/3).
- `opencode-rs --version`: **PASS** on both platforms.
- `opencode-rs debug paths`: **PASS** (isolated paths honored).

## Lifecycle testing (100 cycles)

Command:

```
for i in $(seq 1 100); do
  opencode-rs --standalone run --archived "ping $i" >/dev/null 2>&1 || true
  opencode-rs --standalone session list >/dev/null 2>&1 || fail
done
```

Result: **PASS=100, FAIL=0, duration=656s** (`/tmp/rel-work/lifecycle-result.txt`).

- No session corruption observed; `session list` succeeded every cycle.
- No orphaned managed service processes detected after runs (verified via `ps`).

## Endurance (idle soak)

- Server: `opencode-rs serve --hostname 127.0.0.1 --port 49991`
- Server PID: `57394` (Mac)
- Monitor PID: `57416` (Mac), sampling every 60 s for 1440 samples (24 h).
- CSV: `/tmp/rel-work/soak-rss.csv`

Initial samples:

| elapsed (s) | RSS (KB) | CPU % | threads |
| --- | --- | --- | --- |
| 0 | 47296 | 0.0 | 15 |
| 60 | 18656 | 0.0 | 12 |
| 121 | 23920 | 0.0 | 12 |
| 601 | 21312 | 0.0 | 13 |

RSS stabilized around 18–24 MB after startup; no sustained growth in early samples. **Soak still in progress at time of report** — 24-hour completion not yet claimed. Monitor PID recorded above; completion will be appended to CSV.

## Memory-growth analysis

- Single RSS sample is insufficient; monitor samples every 60 s.
- Observed drop from 47 MB (cold startup) to ~18–24 MB steady state, consistent with allocator release/compaction rather than a leak.
- No unbounded growth detected in available samples.

## Limitations

- 24-hour idle soak on Mac is still running; Fedora soak not yet started (requires remote orchestration).
- Active-session long soak not yet run.
- Fedora lifecycle 100-cycle run pending.
- Clippy full-workspace run not executed in this pass due to time; `cargo fmt --check` passed.
