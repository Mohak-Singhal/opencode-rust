# OpenCode v2.6.7 Performance Report (Phase 69I)

- **Branch**: `parity/opencode-v2.6.7-wave1` (`b2c424c`)
- **Status**: **PENDING FEDORA BENCHMARKS** (SSH MCP tools disconnected; no synthetic or unmeasured numbers are reported here).

## Implemented Performance Changes Awaiting Measurement

1. **`#72725` Weak `ETag` & `If-None-Match` → `304`** (`d2b2127`): avoids retransmitting unchanged bodies; streams prefix + remainder on >2 MiB bodies without buffering unbounded payloads.
2. **`#72717` Per-frame flushed gzip SSE** (`b2c424c`): level-6 gzip with `Z_SYNC_FLUSH` per frame on `GET /api/event` for explicit `Accept-Encoding: gzip` (`q > 0`), preserving `no-transform`.
3. **`#72486` Immediate first streaming delta** (`5d18fe5`): calls `publish_delta` immediately on the leading burst chunk before spawning the trailing `DELTA_BATCH` task, reducing time-to-first-token latency on streamed deltas.

## Benchmarks to Capture on Fedora (median + p95)

- `GET /api/event` frame delivery latency (plain vs `Accept-Encoding: gzip`) and per-frame byte ratio.
- `GET` cacheable JSON endpoint latency & bytes (`200` vs `304 If-None-Match`).
- Streaming time-to-first-delta (`#72486`).
- Process RSS and CPU before/after `d2b2127..b2c424c`.
