//! Small shared REPL helpers (split from `repl` for size): build/mode
//! ids, timestamps, and snapshot (de)compression.

use std::time::{SystemTime, UNIX_EPOCH};

use oc_codemode::codemode::ExecutionBackend;

pub fn build_id() -> String {
    format!("{}+repl1", env!("CARGO_PKG_VERSION"))
}

/// Build identity for Bun/psychoscript snapshots (leaf-1.2.5): distinct from
/// the Rust graph format so the two never cross-restore.
pub fn build_id_for(backend: ExecutionBackend) -> String {
    #[cfg(all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    ))]
    if matches!(backend, ExecutionBackend::BunCodeMode) {
        return format!("{}+bun1", env!("CARGO_PKG_VERSION"));
    }
    let _ = backend;
    build_id()
}

/// The Bun build id regardless of whether the variant is compiled in this
/// configuration (used by the emptiness check, which must recognize Bun
/// rows even in default-feature builds).
pub(super) fn bun_build_id() -> String {
    format!("{}+bun1", env!("CARGO_PKG_VERSION"))
}

/// Warm handle over either backend session (leaf-1.2.5): the Rust actor
/// thread or the Bun pinned-worker psychoscript session. Both expose the
/// same cell/commit surface the service drives.
/// Stable identifier for the Code Mode REPL extension profile (upstream `modeKey`).
pub fn mode_key(agents: bool) -> String {
    if agents {
        "full:agents".into()
    } else {
        "full:plain".into()
    }
}

pub(super) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub(super) fn compress(bytes: &[u8]) -> Vec<u8> {
    zstd::bulk::compress(bytes, 1).unwrap_or_else(|_| bytes.to_vec())
}

pub(super) fn decompress(bytes: &[u8]) -> Result<Vec<u8>, String> {
    zstd::bulk::decompress(bytes, 1 << 26).map_err(|e| format!("unreadable REPL blob: {e}"))
}

// ---------------------------------------------------------------------------
// Service
// ---------------------------------------------------------------------------
