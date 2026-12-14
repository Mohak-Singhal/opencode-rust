//! Persistent REPL sessions for the Rust interpreter (leaf-1.2.2, driver decision D1
//! option B): a dedicated actor thread per warm session owns the thread-affine
//! `Rc` interpreter state, top-level bindings live in one persistent global scope
//! across cells, and the binding graph can be serialized to bytes (cold bindings
//! spilled to a [`SessionStore`] by content hash) and restored after a restart.
//!
//! Format notes (deliberate divergences from upstream psychoscript snapshots —
//! byte compatibility is unattainable and accepted by the driver):
//! - The snapshot is a JSON graph: objects/scopes interned by id, prototypes that
//!   are builtins referenced by name, native builtin functions by path.
//! - Closures persist as printed source (see the printer module) evaluated
//!   in their captured scope on restore. Classes, native functions that are not
//!   builtins, promises, generators, iterators, `arguments`, WeakMap/WeakSet, URL,
//!   Headers and URLSearchParams values are unsupported and fail the snapshot.
//! - Typed-array views persist as their byte slice (shared-buffer identity between
//!   views is lost), lazy `Error.stack` slots are dropped, and symbol identity is
//!   by description (the port's `Sym` is a closed set of well-known symbols).
//! - "Unloaded" bindings are a persistence-level spill: the value is encoded to
//!   the store and referenced by hash in the root snapshot, but the warm actor
//!   keeps the live value (lazy fault-in happens on restore). RAM freeing on
//!   unload is not reproduced.
//!
//! Mid-cell suspend/resume is intentionally NOT implemented here (deferred to
//! leaf-1.2.3): interrupting a cell behaves exactly as in one-shot execution.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use base64::Engine as _;
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};

use crate::codemode::{CodeMode, ExecResult};
use crate::interp::function::{FuncImpl, FuncKind};
use crate::interp::{Binding, Env, Rt, new_env, set_rt};
use crate::object::{Attributes, BytesData, MapData, Obj, ObjKind, Slot};
use crate::value::{JsStr, PropKey, Sym, Value};

// ---------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------

/// Content-addressed blob store for spilled bindings (upstream `SessionStore`):
/// `put` returns the SHA-256 hex key of the exact bytes stored; `get` returns
/// the bytes for a key. Transactional checkpointing is the core layer's concern.
pub trait SessionStore: Send + Sync {
    fn put(&self, bytes: &[u8]) -> String;
    fn get(&self, hash: &str) -> Result<Vec<u8>, String>;
}

/// SHA-256 hex of `bytes` — the blob key, matching upstream's content addressing.
pub fn repl_hash(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// In-memory store (tests, and the no-database fallback).
#[derive(Default)]
pub struct MemorySessionStore {
    map: Mutex<HashMap<String, Vec<u8>>>,
}

impl MemorySessionStore {
    pub fn new() -> MemorySessionStore {
        MemorySessionStore::default()
    }
    pub fn len(&self) -> usize {
        self.map.lock().unwrap().len()
    }
    pub fn is_empty(&self) -> bool {
        self.map.lock().unwrap().is_empty()
    }
}

impl SessionStore for MemorySessionStore {
    fn put(&self, bytes: &[u8]) -> String {
        let hash = repl_hash(bytes);
        self.map
            .lock()
            .unwrap()
            .entry(hash.clone())
            .or_insert_with(|| bytes.to_vec());
        hash
    }
    fn get(&self, hash: &str) -> Result<Vec<u8>, String> {
        self.map
            .lock()
            .unwrap()
            .get(hash)
            .cloned()
            .ok_or_else(|| format!("Missing REPL blob {hash}."))
    }
}

// ---------------------------------------------------------------------------
// Binding metadata
// ---------------------------------------------------------------------------

/// One top-level binding of a REPL session (upstream `SessionBinding` subset the
/// core layer consumes: name/cellId/lastCell/sizeHint/loaded/storeKey).
#[derive(Clone, Debug)]
pub struct BindingInfo {
    pub name: String,
    /// Cell that created the binding (`cell-1` for the seeded `globalThis`).
    pub cell_id: String,
    /// Counter of the last cell that created or changed the binding.
    pub last_cell: u64,
    /// Shallow size estimate (upstream rules): string code units, bytes for
    /// typed arrays, entry/item count for arrays/maps/sets/objects.
    pub size_hint: usize,
    /// False when the value has been spilled to the store and the root snapshot
    /// carries only its hash reference.
    pub loaded: bool,
    pub store_key: Option<String>,
}

/// The untouched seeded `globalThis` (upstream `isUntouchedGlobalThis`): exempt
/// from cold-unload and from making a first cell count as user state.
pub fn is_untouched_global_this(info: &BindingInfo) -> bool {
    info.name == "globalThis"
        && info.cell_id == "cell-1"
        && info.last_cell == 1
        && info.size_hint == 0
}

/// Shallow size estimate for spill decisions.
pub fn size_hint(value: &Value) -> usize {
    match value {
        Value::String(s) => s.len(),
        Value::BigInt(b) => b.to_string().len(),
        Value::Object(o) => match o.kind() {
            ObjKind::Array(a) => a.borrow().items.len(),
            ObjKind::Map(m) => m.borrow().live,
            ObjKind::Set(m) => m.borrow().live,
            ObjKind::Bytes(b) => b.length,
            _ => o.0.props.borrow().len(),
        },
        _ => 0,
    }
}

/// Cheap change token for one binding value: object address for objects, a hash
/// of the primitive representation otherwise. Used to maintain `last_cell`.
fn identity_of(value: &Value) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    match value {
        Value::Undefined => 0u8.hash(&mut h),
        Value::Null => 1u8.hash(&mut h),
        Value::Bool(b) => {
            2u8.hash(&mut h);
            b.hash(&mut h);
        }
        Value::Number(n) => {
            3u8.hash(&mut h);
            n.to_bits().hash(&mut h);
        }
        Value::BigInt(b) => {
            4u8.hash(&mut h);
            b.to_string().hash(&mut h);
        }
        Value::String(s) => {
            5u8.hash(&mut h);
            s.units().hash(&mut h);
        }
        Value::Symbol(s) => {
            6u8.hash(&mut h);
            (*s as u8).hash(&mut h);
        }
        Value::Object(o) => {
            7u8.hash(&mut h);
            (o.addr() as u64).hash(&mut h);
        }
        Value::Tool(t) => {
            8u8.hash(&mut h);
            t.path().join(".").hash(&mut h);
        }
    }
    h.finish()
}

// ---------------------------------------------------------------------------
// Actor session
// ---------------------------------------------------------------------------

/// Result of one REPL cell: the execution outcome plus the session's binding
/// metadata after the cell.
pub struct CellOutcome {
    pub result: ExecResult,
    pub bindings: Vec<BindingInfo>,
    pub cell_counter: u64,
}

enum Msg {
    Eval {
        code: String,
        bindings: Vec<(String, Json)>,
        reply: mpsc::Sender<Result<CellOutcome, String>>,
    },
    Unload {
        names: Vec<String>,
        store: Arc<dyn SessionStore>,
        reply: mpsc::Sender<Result<Vec<(String, String)>, String>>,
    },
    Snapshot {
        reply: mpsc::Sender<Result<Vec<u8>, String>>,
    },
    Bindings {
        reply: mpsc::Sender<Vec<BindingInfo>>,
    },
}

struct ActorState {
    rt: Rt,
    /// Persistent REPL scope: top-level declarations land here across cells.
    global: Env,
    /// Builtins scope (parent of `global`), excluded from snapshots.
    builtins: Env,
    /// The session cancellation flag, installed in `rt.interrupt.cancelled` at
    /// creation; the core layer sets it to interrupt a running cell.
    cancel: Arc<AtomicBool>,
    /// Names installed by runtime construction (builtins, extension globals,
    /// static bindings): never part of the persisted user binding set.
    initial: HashSet<String>,
    cell_counter: u64,
    last_cells: HashMap<String, u64>,
    prev_identity: HashMap<String, u64>,
    /// name -> store hash for bindings spilled via `unload`.
    unloaded: HashMap<String, String>,
}

/// Handle to a warm REPL session living on its own interpreter thread. The core
/// service serializes cells per session.
pub struct ReplSessionHandle {
    tx: Option<mpsc::Sender<Msg>>,
    join: Option<std::thread::JoinHandle<()>>,
    cancel: Arc<AtomicBool>,
}

const REPL_STACK_SIZE: usize = 1 << 29;

impl ReplSessionHandle {
    /// Spawns the actor thread. When `restore` is given, the snapshot is decoded
    /// (faulting spilled bindings through `store`) before the first cell runs;
    /// a decode failure is returned as `Err` and no thread is left running.
    pub fn spawn(
        runtime: CodeMode,
        restore: Option<(Vec<u8>, Arc<dyn SessionStore>)>,
    ) -> Result<ReplSessionHandle, String> {
        Self::spawn_with_cancel(runtime, restore, Arc::new(AtomicBool::new(false)))
    }

    /// Like [`spawn`](Self::spawn) but with a caller-owned cancellation flag:
    /// setting it interrupts the running cell. The flag is reset before each cell.
    pub fn spawn_with_cancel(
        runtime: CodeMode,
        restore: Option<(Vec<u8>, Arc<dyn SessionStore>)>,
        cancel: Arc<AtomicBool>,
    ) -> Result<ReplSessionHandle, String> {
        let cancel_for_actor = cancel.clone();
        let (tx, rx) = mpsc::channel::<Msg>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let join = std::thread::Builder::new()
            .name("codemode-repl".into())
            .stack_size(REPL_STACK_SIZE)
            .spawn(move || {
                actor_main(runtime, rx, ready_tx, cancel_for_actor, restore);
            })
            .map_err(|e| format!("Unable to start the REPL session thread: {e}"))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(ReplSessionHandle {
                tx: Some(tx),
                join: Some(join),
                cancel,
            }),
            Ok(Err(e)) => {
                let _ = join.join();
                Err(e)
            }
            Err(_) => {
                let _ = join.join();
                Err("REPL session thread stopped during startup.".into())
            }
        }
    }

    /// The session cancellation flag: setting it interrupts the running cell
    /// (the actor resets it before each cell).
    pub fn cancel_token(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    fn send<T>(&self, f: impl FnOnce(mpsc::Sender<T>) -> Msg) -> Result<T, String> {
        let (rtx, rrx) = mpsc::channel::<T>();
        let tx = self
            .tx
            .as_ref()
            .ok_or_else(|| "REPL session is closed.".to_string())?;
        tx.send(f(rtx))
            .map_err(|_| "REPL session terminated.".to_string())?;
        rrx.recv()
            .map_err(|_| "REPL session terminated.".to_string())
    }

    /// Runs one cell. `bindings` are per-cell JSON globals visible only during
    /// this cell (upstream's `inputs` scoping).
    pub fn eval_cell(
        &self,
        code: &str,
        bindings: &[(String, Json)],
    ) -> Result<CellOutcome, String> {
        self.send(|reply| Msg::Eval {
            code: code.to_string(),
            bindings: bindings.to_vec(),
            reply,
        })?
    }

    /// Spills the named bindings to `store`, returning `(name, hash)` pairs.
    pub fn unload(
        &self,
        names: &[String],
        store: Arc<dyn SessionStore>,
    ) -> Result<Vec<(String, String)>, String> {
        self.send(|reply| Msg::Unload {
            names: names.to_vec(),
            store,
            reply,
        })?
    }

    /// Serializes the whole session (loaded bindings inline, spilled by hash).
    pub fn snapshot(&self) -> Result<Vec<u8>, String> {
        self.send(|reply| Msg::Snapshot { reply })?
    }

    /// Current binding metadata without running a cell.
    pub fn bindings(&self) -> Result<Vec<BindingInfo>, String> {
        self.send(|reply| Msg::Bindings { reply })
    }

    /// Drops the session asynchronously: the actor thread tears down off the
    /// caller's thread so `forget` paths never block an async executor.
    pub fn forget(mut self) {
        self.tx.take();
        if let Some(join) = self.join.take() {
            std::thread::spawn(move || {
                let _ = join.join();
            });
        }
    }
}

impl Drop for ReplSessionHandle {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

// ---------------------------------------------------------------------------
// Bun session handle (leaf-1.2.3): suspend/resume over the worker RPC seam.
// The worker owns the psychoscript session; this handle owns the run registry
// mirrors (consumed hashes, pre-dropped runs) exactly like upstream repl.ts.
// ---------------------------------------------------------------------------

#[cfg(all(feature = "bun-prototype", target_os = "macos"))]
use crate::bun_backend::SessionOp;

mod actor;
mod printer;
mod snapshot;

use actor::actor_main;
#[cfg(all(feature = "bun-prototype", target_os = "macos"))]
use actor::bun_bindings;
pub use printer::print_function;
use snapshot::{decode_snapshot, encode_snapshot, encode_value_alone};
pub use snapshot::{is_psychoscript_snapshot, is_suspended_session, snapshot_contains_run};

/// One resumed sibling program as reported by the worker.
#[derive(Clone, Debug)]
pub struct ResumedProgram {
    pub run_id: String,
}

/// Outcome of a Bun suspend: the snapshot bytes plus every run the snapshot
/// contains (co-suspended siblings included).
#[derive(Clone)]
pub struct SuspendOutcome {
    pub snapshot: Vec<u8>,
    pub runs: Vec<String>,
    pub bindings: Vec<BindingInfo>,
}

/// Handle to a Bun-worker REPL session (leaf-1.2.3). The worker process holds
/// the psychoscript session keyed by `session_id` in this handle; the handle
/// mirrors upstream's consumed-hash set and pre-dropped-run registry.
#[cfg(all(feature = "bun-prototype", target_os = "macos"))]
pub struct BunReplSession {
    runtime: CodeMode,
    session_id: String,
    consumed: Mutex<std::collections::HashSet<String>>,
    dropped: Mutex<HashMap<String, HashSet<String>>>,
}

#[cfg(all(feature = "bun-prototype", target_os = "macos"))]
impl BunReplSession {
    pub fn new(runtime: CodeMode, session_id: &str) -> BunReplSession {
        BunReplSession {
            runtime,
            session_id: session_id.to_string(),
            consumed: Mutex::new(HashSet::new()),
            dropped: Mutex::new(HashMap::new()),
        }
    }

    fn run_op(
        &self,
        op: &str,
        run_id: Option<&str>,
        code: &str,
        cancelled: Arc<AtomicBool>,
        snapshot: Option<Vec<u8>>,
        names: Option<Vec<String>>,
    ) -> Result<serde_json::Value, String> {
        let sop = SessionOp {
            op: Some(op.to_string()),
            session_id: Some(self.session_id.clone()),
            run_id: run_id.map(String::from),
            snapshot,
            names,
        };
        let result = crate::bun_backend::execute_op_raw(
            code,
            self.runtime.prepared_clone(),
            self.runtime.host_clone(),
            self.runtime.extensions_clone(),
            self.runtime.bindings_clone(),
            self.runtime.limits_clone(),
            Vec::new(),
            cancelled,
            &self.runtime.bun_pool_clone(),
            self.runtime.session_store_clone(),
            sop,
        );
        match result {
            ExecResult::Success { value, .. } => Ok(value),
            ExecResult::Failure { error, .. } => Err(error.message),
        }
    }

    /// Runs one cell on the worker session.
    pub fn eval_cell(
        &self,
        run_id: &str,
        code: &str,
        cancelled: Arc<AtomicBool>,
    ) -> Result<ExecResult, String> {
        self.eval_cell_with_bindings(run_id, code, cancelled, &[])
    }

    /// Runs one cell with per-cell bindings (upstream `inputs` scoping):
    /// they ride as custom globals, visible only during this cell.
    pub fn eval_cell_with_bindings(
        &self,
        run_id: &str,
        code: &str,
        cancelled: Arc<AtomicBool>,
        bindings: &[(String, Json)],
    ) -> Result<ExecResult, String> {
        let sop = SessionOp {
            op: Some("cell".to_string()),
            session_id: Some(self.session_id.clone()),
            run_id: Some(run_id.to_string()),
            snapshot: None,
            names: None,
        };
        Ok(crate::bun_backend::execute_op_raw(
            code,
            self.runtime.prepared_clone(),
            self.runtime.host_clone(),
            self.runtime.extensions_clone(),
            self.runtime.bindings_clone(),
            self.runtime.limits_clone(),
            bindings.to_vec(),
            cancelled,
            &self.runtime.bun_pool_clone(),
            self.runtime.session_store_clone(),
            sop,
        ))
    }

    fn run_op_outcome(
        &self,
        op: &str,
        run_id: Option<&str>,
        code: &str,
        cancelled: Arc<AtomicBool>,
        snapshot: Option<Vec<u8>>,
        names: Option<Vec<String>>,
    ) -> Result<ExecResult, String> {
        let sop = SessionOp {
            op: Some(op.to_string()),
            session_id: Some(self.session_id.clone()),
            run_id: run_id.map(String::from),
            snapshot,
            names,
        };
        Ok(crate::bun_backend::execute_op_raw(
            code,
            self.runtime.prepared_clone(),
            self.runtime.host_clone(),
            self.runtime.extensions_clone(),
            self.runtime.bindings_clone(),
            self.runtime.limits_clone(),
            Vec::new(),
            cancelled,
            &self.runtime.bun_pool_clone(),
            self.runtime.session_store_clone(),
            sop,
        ))
    }

    pub fn bindings(&self, cancelled: Arc<AtomicBool>) -> Result<Vec<BindingInfo>, String> {
        let outcome = self.run_op_outcome("bindings", None, "", cancelled, None, None)?;
        let text = match &outcome {
            ExecResult::Success { value, .. } => value.clone(),
            ExecResult::Failure { error, .. } => return Err(error.message.clone()),
        };
        Ok(bun_bindings(&text))
    }

    /// Spills named bindings to the store; returns (name, hash) pairs.
    pub fn unload(
        &self,
        names: &[String],
        cancelled: Arc<AtomicBool>,
    ) -> Result<Vec<(String, String)>, String> {
        let value = self.run_op("unload", None, "", cancelled, None, Some(names.to_vec()))?;
        let Some(keys) = value.get("keys").and_then(|v| v.as_array()) else {
            return Err("Bun unload returned no keys".into());
        };
        let names_out: Vec<String> = value
            .get("unloaded")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        Ok(names_out
            .into_iter()
            .zip(keys.iter().filter_map(|v| v.as_str().map(String::from)))
            .collect())
    }

    /// Idle snapshot (root) of the whole session.
    pub fn save(&self, cancelled: Arc<AtomicBool>) -> Result<Vec<u8>, String> {
        let value = self.run_op("save", None, "", cancelled, None, None)?;
        let bytes: Vec<u8> = value
            .get("snapshot")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_u64().and_then(|n| u8::try_from(n).ok()))
                    .collect()
            })
            .unwrap_or_default();
        if bytes.is_empty() {
            return Err("Bun save returned no snapshot".into());
        }
        Ok(bytes)
    }

    /// Restores an idle snapshot into the worker session.
    pub fn restore(
        &self,
        bytes: &[u8],
        cancelled: Arc<AtomicBool>,
    ) -> Result<Vec<BindingInfo>, String> {
        let value = self.run_op("restore", None, "", cancelled, Some(bytes.to_vec()), None)?;
        Ok(bun_bindings(
            value.get("bindings").unwrap_or(&serde_json::Value::Null),
        ))
    }

    /// Suspends the running cell `run_id` (and every co-active sibling):
    /// returns one snapshot shared by all runs it contains.
    pub fn suspend(
        &self,
        run_id: &str,
        cancelled: Arc<AtomicBool>,
    ) -> Result<SuspendOutcome, String> {
        let value = self.run_op("suspend", Some(run_id), "", cancelled, None, None)?;
        if value.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            return Err(value
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("Bun suspend failed")
                .to_string());
        }
        let snapshot: Vec<u8> = value
            .get("snapshot")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_u64().and_then(|n| u8::try_from(n).ok()))
                    .collect()
            })
            .unwrap_or_default();
        let runs: Vec<String> = value
            .get("runs")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        Ok(SuspendOutcome {
            snapshot,
            runs,
            bindings: bun_bindings(value.get("bindings").unwrap_or(&serde_json::Value::Null)),
        })
    }

    /// Resumes one run from a suspended snapshot. Dedupes by snapshot hash:
    /// a second resume of the same bytes fails (upstream `consumedHashes`),
    /// and runs pre-discarded via [`drop_resumed`] are honored.
    pub fn resume(
        &self,
        run_id: &str,
        snapshot: &[u8],
        cancelled: Arc<AtomicBool>,
    ) -> Result<ExecResult, String> {
        let hash = repl_hash(snapshot);
        if self.consumed.lock().unwrap().contains(&hash) {
            return Err(format!(
                "Suspended session snapshot for run {run_id} was already consumed."
            ));
        }
        let result = self.run_op_outcome(
            "resume",
            Some(run_id),
            "",
            cancelled,
            Some(snapshot.to_vec()),
            None,
        );
        self.consumed.lock().unwrap().insert(hash);
        match result {
            Ok(v) => Ok(v),
            Err(e) => Err(e),
        }
    }

    /// Cancels exactly one resumed/live sibling program (upstream `dropResumed`).
    pub fn drop_resumed(
        &self,
        run_id: &str,
        snapshot: Option<&[u8]>,
        cancelled: Arc<AtomicBool>,
    ) -> Result<(), String> {
        if let Some(bytes) = snapshot {
            if is_suspended_session(bytes) {
                let hash = repl_hash(bytes);
                if !self.consumed.lock().unwrap().contains(&hash) {
                    self.dropped
                        .lock()
                        .unwrap()
                        .entry(hash)
                        .or_default()
                        .insert(run_id.to_string());
                }
            }
        }
        self.run_op(
            "drop",
            Some(run_id),
            "",
            cancelled,
            snapshot.map(|b| b.to_vec()),
            None,
        )?;
        Ok(())
    }

    /// Forgets the worker session entirely.
    pub fn forget(&self, cancelled: Arc<AtomicBool>) -> Result<(), String> {
        self.run_op("forget", None, "", cancelled, None, None)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
