//! Warm REPL entry state: the per-session mutable state (backend, store,
//! mode, epoch, busy/active-run tracking) and its live-handle side channel
//! (split from `repl` for size).

use std::collections::HashSet;
use std::sync::Arc;

use parking_lot::Mutex;

use oc_codemode::codemode::ExecutionBackend;

use super::store::TrackedStore;
use super::warm::WarmHandle;

pub(super) struct EntryState {
    pub(super) handle: Option<Arc<WarmHandle>>,
    pub(super) backend: ExecutionBackend,
    pub(super) store: Option<Arc<TrackedStore>>,
    pub(super) runtime_id: usize,
    pub(super) mode_key: String,
    pub(super) persisted: bool,
    pub(super) max_visible_seq: i64,
    pub(super) last_used_ms: i64,
    pub(super) location: Option<String>,
    pub(super) subagent: bool,
    pub(super) active_runs: HashSet<String>,
    pub(super) busy: bool,
    /// Invalidated by `forget` and blob failures (upstream entry epoch): a cell that
    /// captured an older epoch must not persist its commit.
    pub(super) epoch: u64,
}

pub(super) struct Entry {
    pub(super) state: Mutex<EntryState>,
    /// Separate from `state`: evaluation holds that mutex while the Bun worker is running, but a handoff must be
    /// able to address the same pinned worker concurrently with the in-flight cell.
    pub(super) live_handle: Mutex<Option<Arc<WarmHandle>>>,
    pub(super) live_store: Mutex<Option<Arc<TrackedStore>>>,
    pub(super) active_runs: Mutex<HashSet<String>>,
    // Read only by the Bun-backend suspend path; kept (unused) in other builds so the entry layout is uniform.
    #[cfg_attr(
        not(all(
            feature = "bun-prototype",
            any(target_os = "macos", target_os = "linux")
        )),
        allow(dead_code)
    )]
    pub(super) suspend_lock: Mutex<()>,
    /// Caller-owned cancellation flag for the warm actor (execute_in sets it).
    pub(super) cancel: Arc<std::sync::atomic::AtomicBool>,
    /// Blob hashes whose deletion is deferred while sibling cells are live on
    /// this entry (upstream `pendingCleanup`): a cell faulting a just-deleted
    /// blob mid-flight must not fail. Flushed when the last run settles.
    pub(super) pending_blob_deletes: Mutex<HashSet<String>>,
}

impl Entry {
    pub(super) fn new() -> Entry {
        Entry {
            live_handle: Mutex::new(None),
            live_store: Mutex::new(None),
            active_runs: Mutex::new(HashSet::new()),
            suspend_lock: Mutex::new(()),
            pending_blob_deletes: Mutex::new(HashSet::new()),
            cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            state: Mutex::new(EntryState {
                handle: None,
                backend: ExecutionBackend::Rust,
                store: None,
                runtime_id: 0,
                mode_key: String::new(),
                persisted: false,
                max_visible_seq: 0,
                last_used_ms: 0,
                location: None,
                subagent: false,
                active_runs: HashSet::new(),
                busy: false,
                epoch: 0,
            }),
        }
    }
}

impl Entry {
    pub(super) fn publish_handle(
        &self,
        handle: Option<Arc<WarmHandle>>,
        store: Option<Arc<TrackedStore>>,
    ) {
        *self.live_handle.lock() = handle;
        *self.live_store.lock() = store;
    }
}
