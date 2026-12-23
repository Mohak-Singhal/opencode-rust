# OpenCode v2.6.7 Performance Report (Phase 69I)

- **Date**: 2026-12-22
- **Host**: Fedora Linux (`ssh fedora-ts`, 6 cores, `7.0 GiB` RAM)
- **Upstream `v2.6.7` binary**: `/home/fefora/oc-ref-267/packages/cli/dist/cli-linux-x64/bin/opencode` (`250,820,784 B` / `240 MB`, SHA-256 `5766e4d8450e53778d3c6225d51e34a19c88177136378c005c2533be6fcc071a`)
- **Rust `opencode-rs` binary**: `/home/fefora/oc-p66/target/release/opencode-rs` (`lto = "fat"`, `codegen-units = 1`, `strip = true`, `116,751,688 B` / `112 MB`, SHA-256 `8cc34521c8cd1d56cb88946dcda67ab48987d4d281546c0fbafb5a534bd74b90`, built in `29m 09s`)
- **Raw data**: `/tmp/p69_cert_bench_auth.json` on Fedora (`10` CLI trials per flag + `3` consecutive isolated server runs).

## Summary Comparison

| Metric | Upstream `v2.6.7` | Rust `opencode-rs` | Delta |
|---|---|---|---|
| **Binary size** | `250,820,784 B` (`240 MB`) | **`116,751,688 B` (`112 MB`)** | **2.15× smaller** |
| **CLI `--version` median / p95** (`n=10`) | `120.97 ms` / `125.01 ms` | **`7.19 ms` / `9.49 ms`** | **16.8× faster** |
| **CLI `--help` median / p95** (`n=10`) | `119.27 ms` / `123.17 ms` | **`7.32 ms` / `9.53 ms`** | **16.3× faster** |
| **Server ready time** (Runs 1–3) | `390.0 / 424.3 / 398.5 ms` | **`103.1 / 103.5 / 103.9 ms`** | **~3.9× faster** |
| **Idle RSS** (Runs 1–3) | `165.9 / 165.5 / 167.3 MB` | **`84.1 / 88.1 / 87.4 MB`** | **~1.9× lower** |
| **End-of-suite RSS** (Runs 1–3) | `172.8 / 172.2 / 172.6 MB` | **`124.9 / 127.0 / 127.1 MB`** | **~1.36× lower** |
| **Idle / End open FDs** (Runs 1–3) | `11 → 11` | `15 → 21–22` | Slightly higher post-session FDs |

## Per-Endpoint Latency (3 Consecutive Authenticated Runs)

| Endpoint | Upstream `v2.6.7` (ms) | Rust `opencode-rs` (ms) | Notes |
|---|---|---|---|
| `GET /api/info` (`200`) | `1.83 / 2.34 / 2.37` | **`0.57 / 0.63 / 0.58`** | ~3.7× faster |
| `GET /api/session` (`200`) | `3.12 / 4.72 / 5.06` | **`1.62 / 0.99 / 0.99`** | ~3.6× faster |
| `POST /api/session` (`200`) | **`15.50 / 13.92 / 20.95`** | `254.65 / 237.44 / 248.22` | Cold first-session-create regression/init cost (~245 ms); candidate for follow-up profiling |
| `GET /api/session/{id}` (`200`) | `5.11 / 3.89 / 5.70` | **`1.05 / 1.05 / 1.25`** | ~4.4× faster |
| `GET /api/session/{id}/permission` (`200`) | `4.08 / 3.31 / 5.23` | **`0.56 / 0.64 / 1.19`** | ~5.2× faster |
| `DELETE /api/session/{id}` (`204`) | `10.23 / 12.73 / 13.77` | **`1.08 / 2.05 / 1.53`** | ~7.9× faster |
| `GET /api/experimental/job` (`200`) | `3.59 / 4.15 / 3.38` | **`0.67 / 1.08 / 0.65`** | ~4.6× faster |
| `POST .../cancel?quiet=true` (`204`) | `2.46 / 2.18 / 2.40` | **`0.55 / 0.63 / 0.40`** | ~4.4× faster |
| `GET /api/event` gzip first chunk | `6.28 / 5.10 / 5.42` | **`0.63 / 1.03 / 0.62`** | ~7.4× faster (`133–136 B` gzip payload matched upstream) |

## Verified Unit-Level Performance Changes

- **`#72725`** weak `ETag` / `If-None-Match` → `304` (`oc-server --lib etag` **4/4 PASS**).
- **`#72717`** per-frame flushed gzip SSE (`oc-server --lib sse_gzip` **3/3 PASS**; live `server.connected` verified `Content-Encoding: gzip` + `Cache-Control: no-transform` across all 3 runs).
- **`#72486`** immediate leading streaming delta (`oc-core` compiled and verified in `opencode-rs` release build).


## Phase 70 Cold/Warm Session Benchmark Addendum (`/tmp/p70_cert_bench.json`)

- **Rust (`LTO=off`, `codegen-units=16`)**: `ready_ms` `27.68–28.01 ms`, `idle_rss_mb` `56.26–57.71 MB`, cold `POST /api/session` (`n=8`) min/median/p95/max **`547.03 / 569.68 / 588.15 / 588.15 ms`**, warm `POST /api/session` (`n=5` ×3) median **`1.07–1.64 ms`** (`p95 1.33–1.80 ms`), gzip SSE **`0.73–0.95 ms`**.
- **Upstream `v2.6.7`**: `ready_ms` `365.23–380.58 ms`, `idle_rss_mb` `149.03–150.32 MB`, cold `POST /api/session` (`n=8`) min/median/p95/max **`13.32 / 29.56 / 32.58 / 32.58 ms`**, warm `POST /api/session` (`n=5` ×3) median **`7.08–7.34 ms`** (`p95 8.58–9.19 ms`), gzip SSE **`5.50–7.10 ms`**.
- Rust initializes SQLite/location lazily on first `POST /api/session` (trading higher first-create latency for 13.6× faster socket listen and 4.4–6.8× faster warm session creation).


## Phase 71 Measurement Status (2026-12-23)

The Phase 69/70 measurements above describe earlier release binaries. The Rust release binary currently on disk (SHA-256 `675ac1212773c5fa4e6ae7cb42b6314a14371dc5dd70c9e631b93bc752042689`) predates the latest Plan-agent and feature-flag fixes, so these numbers are not attributed to the current source state. No current-binary performance measurements were taken. The release rebuild is paused while a Sequoia OS acceptance workload runs, per the workspace isolation requirement. The known cold session creation gap remains approximately 547–588 ms Rust versus 13–33 ms upstream in the previous Phase 70 measurements.

## Phase 72 Measurement Status (2026-12-23)

The current source has been rebuilt as a debug executable for differential and PTY verification (SHA-256 `78e5dc2d9b69c9b69afb72a71b22bf9ff4efb9b9847b56b534d313f5fe6c3ac1`). This is not an optimized release artifact. No current optimized startup, latency, RSS, CPU, file-descriptor, concurrency, binary-size, or cleanup measurements are claimed. Prior Phase 70 figures remain historical only; the cold session initialization gap is still an unresolved investigation item.

## Phase 75 Startup PTY Observation

At 100×30, the Rust default-model footer was absent at the 8-second capture and present by the 25-second capture. The latter matched upstream's visible prompt/model footer after masking only project root and version. This is not a controlled latency benchmark; first-model render timing and optimized performance/resource metrics remain open.
