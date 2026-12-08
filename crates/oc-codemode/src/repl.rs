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
//! - Closures persist as printed source (see the printer at the bottom) evaluated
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

use crate::ast::{
    BinaryOp, Expr, Function, FunctionBody, FunctionKind, Lit, LitValue, LogicalOp,
    ObjectMember, Pat, PropKey as AstPropKey, Stmt, Template, UnaryOp, UpdateOp,
};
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
    info.name == "globalThis" && info.cell_id == "cell-1" && info.last_cell == 1 && info.size_hint == 0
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
        Self::spawn_with_cancel(
            runtime,
            restore,
            Arc::new(AtomicBool::new(false)),
        )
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

fn actor_main(
    runtime: CodeMode,
    rx: mpsc::Receiver<Msg>,
    ready: mpsc::Sender<Result<(), String>>,
    cancel: Arc<AtomicBool>,
    restore: Option<(Vec<u8>, Arc<dyn SessionStore>)>,
) {
    // Host futures poll on this thread inside the caller's tokio context for
    // one-shot runs; give the actor its own current-thread runtime handle.
    let tokio_rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let _enter = tokio_rt.as_ref().ok().map(|rt| rt.enter());
    let created = runtime.repl_create(cancel.clone());
    let mut state = match created {
        Ok((rt, builtins)) => {
            let global = new_env(Some(&builtins));
            let initial: HashSet<String> =
                global.vars.borrow().keys().map(|k| k.to_string()).collect();
            ActorState {
                rt,
                global,
                builtins,
                cancel,
                initial,
                cell_counter: 0,
                last_cells: HashMap::new(),
                prev_identity: HashMap::new(),
                unloaded: HashMap::new(),
            }
        }
        Err(result) => {
            let _ = ready.send(Err(format!("REPL session setup failed: {result:?}")));
            return;
        }
    };
    // Seed an empty per-session `globalThis` as a real binding so cell-1 writes
    // persist and cold values unload cleanly (upstream `seedGlobalThis`).
    seed_global_this(&mut state);
    if let Some((bytes, store)) = restore {
        match decode_snapshot(&runtime, &state.rt, &state.global, &state.builtins, &bytes, Some(store.as_ref())) {
            Ok(restored) => {
                state.cell_counter = restored.cell_counter;
                state.last_cells = restored.last_cells;
            }
            Err(e) => {
                teardown_actor(&state);
                let _ = ready.send(Err(e));
                return;
            }
        }
    }
    refresh_identities(&mut state);
    let _ = ready.send(Ok(()));
    while let Ok(msg) = rx.recv() {
        match msg {
            Msg::Eval {
                code,
                bindings,
                reply,
            } => {
                let _ = reply.send(actor_eval(&runtime, &mut state, &code, &bindings));
            }
            Msg::Unload { names, store, reply } => {
                let _ = reply.send(actor_unload_inner(&mut state, &names, store));
            }
            Msg::Snapshot { reply } => {
                let _ = reply.send(encode_snapshot(&state));
            }
            Msg::Bindings { reply } => {
                let _ = reply.send(collect_bindings(&state));
            }
        }
    }
    teardown_actor(&state);
}

fn teardown_actor(state: &ActorState) {
    state.rt.runner.teardown();
    state.rt.hosted.borrow_mut().clear();
    set_rt(None);
    crate::interp::teardown_envs();
    crate::object::teardown_registry();
}

fn seed_global_this(state: &mut ActorState) {
    let exists = state.global.vars.borrow().contains_key("globalThis");
    if exists {
        return;
    }
    let bag = Obj::ordinary(&state.rt.builtins.object);
    state.global.set_binding(
        Rc::from("globalThis"),
        Binding {
            mutable: false,
            value: Value::Object(bag),
            initialized: true,
        },
    );
    state.last_cells.insert("globalThis".into(), 1);
}

fn refresh_identities(state: &mut ActorState) {
    state.prev_identity.clear();
    let vars = state.global.vars.borrow();
    for (name, binding) in vars.iter() {
        if !state.initial.contains(name.as_ref()) {
            state
                .prev_identity
                .insert(name.to_string(), identity_of(&binding.value));
        }
    }
}

fn collect_bindings(state: &ActorState) -> Vec<BindingInfo> {
    let vars = state.global.vars.borrow();
    let mut out = Vec::new();
    for (name, binding) in vars.iter() {
        let name = name.to_string();
        if state.initial.contains(&name) {
            continue;
        }
        let unloaded = state.unloaded.get(&name);
        out.push(BindingInfo {
            cell_id: if name == "globalThis" {
                "cell-1".into()
            } else {
                format!("cell-{}", state.last_cells.get(&name).copied().unwrap_or(0))
            },
            last_cell: state.last_cells.get(&name).copied().unwrap_or(0),
            size_hint: size_hint(&binding.value),
            loaded: unloaded.is_none(),
            store_key: unloaded.cloned(),
            name,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn collect_pat_names(pat: &Pat, out: &mut Vec<String>) {
    match pat {
        Pat::Ident(i) => out.push(i.name.to_string()),
        Pat::Object { properties, .. } => {
            for prop in properties {
                use crate::ast::ObjectPatMember;
                match prop {
                    ObjectPatMember::Rest { argument, .. } => collect_pat_names(argument, out),
                    ObjectPatMember::Prop(p) => collect_pat_names(&p.value, out),
                }
            }
        }
        Pat::Array { elements, .. } => {
            for e in elements.iter().flatten() {
                collect_pat_names(e, out);
            }
        }
        Pat::Rest { argument, .. } => collect_pat_names(argument, out),
        Pat::Assign { left, .. } => collect_pat_names(left, out),
        Pat::Member(_) => {}
    }
}

fn actor_eval(
    runtime: &CodeMode,
    state: &mut ActorState,
    code: &str,
    bindings: &[(String, Json)],
) -> Result<CellOutcome, String> {
    // REPL redeclaration: names this cell declares at top level replace any
    // existing session binding of the same name (upstream REPL allows it).
    if let Ok(program) = crate::codemode::parse_program(code) {
        let mut declared: Vec<String> = Vec::new();
        for stmt in &program.body {
            match stmt {
                Stmt::VarDecl(d) => {
                    for decl in &d.declarations {
                        collect_pat_names(&decl.id, &mut declared);
                    }
                }
                Stmt::FunctionDecl(f) => {
                    if let Some(id) = &f.id {
                        declared.push(id.name.to_string());
                    }
                }
                Stmt::ClassDecl(c) => {
                    if let Some(id) = &c.id {
                        declared.push(id.name.to_string());
                    }
                }
                _ => {}
            }
        }
        if !declared.is_empty() {
            let mut vars = state.global.vars.borrow_mut();
            for name in &declared {
                vars.remove(name.as_str());
            }
        }
    }
    // Per-cell bindings: installed for this cell only (outer-global shadowing),
    // then the previous binding (if any) is restored.
    let mut saved: Vec<(String, Option<Binding>)> = Vec::new();
    for (name, value) in bindings {
        let previous = state.global.vars.borrow_mut().remove(name.as_str());
        saved.push((name.clone(), previous));
        let value = crate::data::from_json_value(&state.rt, value);
        state.global.set_binding(
            Rc::from(name.as_str()),
            Binding {
                mutable: false,
                value,
                initialized: true,
            },
        );
    }
    state.cancel.store(false, Ordering::Relaxed);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        runtime.repl_cell(&state.rt, &state.global, code)
    }));
    for (name, previous) in saved {
        match previous {
            Some(binding) => state.global.set_binding(Rc::from(name.as_str()), binding),
            None => {
                state.global.vars.borrow_mut().remove(name.as_str());
            }
        }
    }
    let result = match result {
        Ok(r) => r,
        Err(_) => {
            return Err("REPL interpreter panicked during cell execution.".into());
        }
    };
    state.cell_counter += 1;
    // Maintain last_cell: a binding's last-used cell advances when it is new or
    // its value identity changed this cell.
    let counter = state.cell_counter;
    {
        let vars = state.global.vars.borrow();
        for (name, binding) in vars.iter() {
            let name = name.to_string();
            if state.initial.contains(&name) {
                continue;
            }
            let ident = identity_of(&binding.value);
            let changed = state.prev_identity.get(&name).copied() != Some(ident);
            if changed {
                // A rewritten binding is live again: drop any spill record.
                state.unloaded.remove(&name);
                state.last_cells.insert(name.clone(), counter);
                state.prev_identity.insert(name, ident);
            }
        }
    }
    // Forget spill records for bindings that disappeared.
    let live: HashSet<String> = state
        .global
        .vars
        .borrow()
        .keys()
        .map(|k| k.to_string())
        .collect();
    state.unloaded.retain(|name, _| live.contains(name));
    state.last_cells.retain(|name, _| live.contains(name));
    state.prev_identity.retain(|name, _| live.contains(name));
    Ok(CellOutcome {
        result,
        bindings: collect_bindings(state),
        cell_counter: state.cell_counter,
    })
}

fn actor_unload_inner(
    state: &mut ActorState,
    names: &[String],
    store: Arc<dyn SessionStore>,
) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    for name in names {
        let value = {
            let vars = state.global.vars.borrow();
            match vars.get(name.as_str()) {
                Some(b) => b.value.clone(),
                None => continue,
            }
        };
        let bytes = encode_value_alone(&state.rt, &state.global, &state.builtins, &value)?;
        let hash = store.put(&bytes);
        state.unloaded.insert(name.clone(), hash.clone());
        out.push((name.clone(), hash));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Graph serialization
// ---------------------------------------------------------------------------

fn enc_units(units: &[u16]) -> String {
    let mut bytes = Vec::with_capacity(units.len() * 2);
    for u in units {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn dec_units(s: &str) -> Result<Vec<u16>, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(s)
        .map_err(|e| format!("bad repl string encoding: {e}"))?;
    if bytes.len() % 2 != 0 {
        return Err("odd repl string byte length".into());
    }
    Ok(bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect())
}

fn enc_jsstr(s: &JsStr) -> String {
    enc_units(s.units())
}

fn dec_jsstr(s: &str) -> Result<JsStr, String> {
    Ok(JsStr::from_units(dec_units(s)?))
}

/// Builtin prototype objects by stable name, for proto references.
fn builtin_protos(rt: &Rt) -> Vec<(String, Obj)> {
    let b = &rt.builtins;
    let mut out: Vec<(String, Obj)> = vec![
        ("Object".into(), b.object.clone()),
        ("Function".into(), b.function.clone()),
        ("Array".into(), b.array.clone()),
        ("String".into(), b.string.clone()),
        ("Number".into(), b.number.clone()),
        ("BigInt".into(), b.bigint.clone()),
        ("Boolean".into(), b.boolean.clone()),
        ("Symbol".into(), b.symbol.clone()),
        ("Date".into(), b.date.clone()),
        ("RegExp".into(), b.regexp.clone()),
        ("Map".into(), b.map.clone()),
        ("Set".into(), b.set.clone()),
        ("WeakMap".into(), b.weak_map.clone()),
        ("WeakSet".into(), b.weak_set.clone()),
        ("URL".into(), b.url.clone()),
        ("URLSearchParams".into(), b.url_search_params.clone()),
        ("Headers".into(), b.headers.clone()),
        ("Uint8Array".into(), b.uint8_array.clone()),
        ("Buffer".into(), b.buffer.clone()),
        ("TextEncoder".into(), b.text_encoder.clone()),
        ("TextDecoder".into(), b.text_decoder.clone()),
        ("Promise".into(), b.promise.clone()),
        ("Iterator".into(), b.iterator.clone()),
        ("IteratorHelper".into(), b.iterator_helper.clone()),
        ("AsyncIterator".into(), b.async_iterator.clone()),
        ("Generator".into(), b.generator.clone()),
        ("AsyncGenerator".into(), b.async_generator.clone()),
    ];
    for (t, obj) in &b.errors {
        out.push((format!("Error:{}", t.name()), obj.clone()));
    }
    out
}

/// Walk builtin prototypes (and optionally initial global bindings) collecting
/// native function objects by `ProtoName.key` / `global.name` paths.
fn builtin_fn_paths(rt: &Rt, global: &Env, include_globals: bool) -> HashMap<usize, String> {
    fn walk(path_prefix: &str, obj: &Obj, map: &mut HashMap<usize, String>) {
        for (key, slot) in obj.0.props.borrow().iter() {
            let Slot::Data { value, .. } = slot else { continue };
            let Value::Object(f) = value else { continue };
            if matches!(f.kind(), ObjKind::Function(_)) {
                if let Some(k) = key.as_str() {
                    map.entry(f.addr())
                        .or_insert_with(|| format!("{path_prefix}.{}", k.to_rust()));
                }
            }
        }
    }
    let mut map = HashMap::new();
    for (name, proto) in builtin_protos(rt) {
        walk(&name, &proto, &mut map);
    }
    if include_globals {
        let vars = global.vars.borrow();
        for (name, binding) in vars.iter() {
            if let Value::Object(f) = &binding.value {
                if matches!(f.kind(), ObjKind::Function(_)) {
                    map.entry(f.addr())
                        .or_insert_with(|| format!("global.{name}"));
                }
            }
        }
    }
    map
}

struct Encoder {
    global_addr: usize,
    builtins_addr: usize,
    objects: Vec<Json>,
    obj_ids: HashMap<usize, usize>,
    scopes: Vec<Json>,
    scope_ids: HashMap<usize, usize>,
    builtin_fns: HashMap<usize, String>,
    proto_by_addr: HashMap<usize, String>,
}

impl Encoder {
    fn new(rt: &Rt, global: &Env, builtins: &Env) -> Encoder {
        let mut proto_by_addr = HashMap::new();
        for (name, obj) in builtin_protos(rt) {
            proto_by_addr.insert(obj.addr(), name);
        }
        Encoder {
            global_addr: Rc::as_ptr(global) as usize,
            builtins_addr: Rc::as_ptr(builtins) as usize,
            objects: Vec::new(),
            obj_ids: HashMap::new(),
            scopes: Vec::new(),
            scope_ids: HashMap::new(),
            builtin_fns: builtin_fn_paths(rt, builtins, true),
            proto_by_addr,
        }
    }

    fn scope_ref(&mut self, env: &Env) -> Result<Json, String> {
        let addr = Rc::as_ptr(env) as usize;
        if addr == self.global_addr {
            return Ok(json!({"g": 1}));
        }
        if addr == self.builtins_addr {
            return Ok(json!({"none": 1}));
        }
        if let Some(id) = self.scope_ids.get(&addr) {
            return Ok(json!({"id": id}));
        }
        let id = self.scopes.len();
        self.scope_ids.insert(addr, id);
        self.scopes.push(Json::Null);
        let parent = match &env.parent {
            Some(p) => self.scope_ref(p)?,
            None => json!({"none": 1}),
        };
        let mut vars = serde_json::Map::new();
        for (name, binding) in env.vars.borrow().iter() {
            vars.insert(
                name.to_string(),
                json!({
                    "m": binding.mutable,
                    "i": binding.initialized,
                    "v": self.value(&binding.value)?,
                }),
            );
        }
        self.scopes[id] = json!({"p": parent, "vars": vars});
        Ok(json!({"id": id}))
    }

    fn value(&mut self, v: &Value) -> Result<Json, String> {
        Ok(match v {
            Value::Undefined => json!({"u": 0}),
            Value::Null => json!({"null": 1}),
            Value::Bool(b) => json!({"b": b}),
            Value::Number(n) => json!({"n": n.to_bits()}),
            Value::BigInt(b) => json!({"bi": b.to_string()}),
            Value::String(s) => json!({"s": enc_jsstr(s)}),
            Value::Symbol(s) => json!({"sym": s.description()}),
            Value::Tool(_) => {
                return Err("tool namespace references cannot be persisted in a REPL snapshot".into());
            }
            Value::Object(o) => {
                if let Some(path) = self.builtin_fns.get(&o.addr()) {
                    json!({"bf": path})
                } else if let Some(name) = self.proto_by_addr.get(&o.addr()) {
                    json!({"bp": name})
                } else {
                    json!({"o": self.object(o)?})
                }
            }
        })
    }

    fn proto_ref(&mut self, proto: &Option<Obj>) -> Result<Json, String> {
        match proto {
            None => Ok(json!({"none": 1})),
            Some(p) => {
                if let Some(name) = self.proto_by_addr.get(&p.addr()) {
                    Ok(json!({"builtin": name}))
                } else {
                    Ok(json!({"id": self.object(p)?}))
                }
            }
        }
    }

    fn object(&mut self, obj: &Obj) -> Result<usize, String> {
        let addr = obj.addr();
        if let Some(id) = self.obj_ids.get(&addr) {
            return Ok(*id);
        }
        let id = self.objects.len();
        self.obj_ids.insert(addr, id);
        self.objects.push(Json::Null);
        let proto = self.proto_ref(&obj.0.proto.borrow())?;
        let extensible = obj.0.extensible.get();
        let is_array = matches!(obj.kind(), ObjKind::Array(_));
        let mut props = Vec::new();
        for (key, slot) in obj.0.props.borrow().iter() {
            // Array `length` is derived from items; index props live in items.
            if is_array {
                if let Some(k) = key.as_str() {
                    if k.to_rust() == "length" {
                        continue;
                    }
                }
            }
            let key_enc = match key {
                PropKey::Str(s) => json!({"s": enc_jsstr(s)}),
                PropKey::Sym(s) => json!({"sym": s.description()}),
            };
            match slot {
                Slot::Data { value, attrs } => {
                    props.push(json!(["d", key_enc, self.value(value)?, [attrs.writable, attrs.enumerable, attrs.configurable]]));
                }
                Slot::LazyData { .. } => {
                    // Error.stack-style lazy slots are dropped (documented).
                    continue;
                }
                Slot::Accessor { .. } => {
                    return Err("native accessor properties cannot be persisted in a REPL snapshot".into());
                }
                Slot::JsAccessor {
                    get,
                    set,
                    enumerable,
                    configurable,
                } => {
                    let g = match get {
                        Some(v) => self.value(v)?,
                        None => Json::Null,
                    };
                    let s = match set {
                        Some(v) => self.value(v)?,
                        None => Json::Null,
                    };
                    props.push(json!(["a", key_enc, g, s, *enumerable, *configurable]));
                }
            }
        }
        let node = match obj.kind() {
            ObjKind::Ordinary => json!({"k": "ordinary"}),
            ObjKind::Error(_) => json!({"k": "error"}),
            ObjKind::Array(a) => {
                let data = a.borrow();
                let items: Vec<Json> = data
                    .items
                    .iter()
                    .map(|item| match item {
                        Some(v) => self.value(v),
                        None => Ok(Json::Null),
                    })
                    .collect::<Result<_, String>>()?;
                json!({"k": "array", "items": items, "attrs": [data.elements.writable, data.elements.enumerable, data.elements.configurable]})
            }
            ObjKind::Date(d) => json!({"k": "date", "ms": d.get().to_bits()}),
            ObjKind::RegExp(d) => {
                json!({"k": "regexp", "src": d.source, "flags": d.flags, "last": d.last_index().to_bits()})
            }
            ObjKind::Map(m) => {
                let data = m.borrow();
                let entries: Vec<Json> = data
                    .entries
                    .iter()
                    .filter_map(|e| e.as_ref())
                    .map(|(k, v)| Ok(json!([self.value(k)?, self.value(v)?])))
                    .collect::<Result<_, String>>()?;
                json!({"k": "map", "entries": entries})
            }
            ObjKind::Set(m) => {
                let data = m.borrow();
                let entries: Vec<Json> = data
                    .entries
                    .iter()
                    .filter_map(|e| e.as_ref())
                    .map(|(k, _)| self.value(k))
                    .collect::<Result<_, String>>()?;
                json!({"k": "set", "entries": entries})
            }
            ObjKind::Bytes(b) => {
                let bytes = b.to_vec();
                json!({"k": "bytes", "node": b.node, "data": base64::engine::general_purpose::STANDARD.encode(bytes)})
            }
            ObjKind::Function(f) => match &f.imp {
                FuncImpl::Native(_) => {
                    return Err("native functions cannot be persisted in a REPL snapshot".into());
                }
                FuncImpl::Closure(closure) => {
                    let src = print_function(&closure.func)?;
                    let env = closure
                        .env
                        .borrow()
                        .clone()
                        .ok_or_else(|| "closure environment was torn down".to_string())?;
                    let env_ref = self.scope_ref(&env)?;
                    json!({"k": "function", "src": src, "env": env_ref})
                }
            },
            other => {
                return Err(format!(
                    "values of kind {} cannot be persisted in a REPL snapshot",
                    match other {
                        ObjKind::Arguments => "arguments",
                        ObjKind::Promise(_) => "promise",
                        ObjKind::Generator(_) => "generator",
                        ObjKind::Iterator(_) => "iterator",
                        ObjKind::WeakMap(_) => "WeakMap",
                        ObjKind::WeakSet(_) => "WeakSet",
                        ObjKind::URLSearchParams(_) => "URLSearchParams",
                        ObjKind::Headers(_) => "Headers",
                        ObjKind::URL(_) => "URL",
                        _ => "unsupported",
                    }
                ));
            }
        };
        let mut node = node.as_object().cloned().unwrap_or_default();
        node.insert("p".into(), proto);
        node.insert("x".into(), json!(extensible));
        node.insert("props".into(), json!(props));
        self.objects[id] = Json::Object(node);
        Ok(id)
    }
}

fn encode_snapshot(state: &ActorState) -> Result<Vec<u8>, String> {
    let mut enc = Encoder::new(&state.rt, &state.global, &state.builtins);
    let mut bindings = serde_json::Map::new();
    let vars = state.global.vars.borrow();
    for (name, binding) in vars.iter() {
        let name = name.to_string();
        if state.initial.contains(&name) {
            continue;
        }
        let last = state.last_cells.get(&name).copied().unwrap_or(0);
        let entry = if let Some(hash) = state.unloaded.get(&name) {
            json!({"m": binding.mutable, "i": binding.initialized, "last": last, "sk": hash})
        } else {
            let v = enc.value(&binding.value)?;
            json!({"m": binding.mutable, "i": binding.initialized, "last": last, "v": v})
        };
        bindings.insert(name, entry);
    }
    drop(vars);
    let doc = json!({
        "format": 1,
        "cell_counter": state.cell_counter,
        "bindings": bindings,
        "scopes": enc.scopes,
        "objects": enc.objects,
    });
    Ok(serde_json::to_vec(&doc).map_err(|e| e.to_string())?)
}

/// Encodes one binding value as a standalone graph document (for spill blobs).
fn encode_value_alone(rt: &Rt, global: &Env, builtins: &Env, value: &Value) -> Result<Vec<u8>, String> {
    let mut enc = Encoder::new(rt, global, builtins);
    let v = enc.value(value)?;
    let doc = json!({"format": 1, "value": v, "scopes": enc.scopes, "objects": enc.objects});
    Ok(serde_json::to_vec(&doc).map_err(|e| e.to_string())?)
}

struct Restored {
    cell_counter: u64,
    last_cells: HashMap<String, u64>,
}

struct Decoder<'a> {
    runtime: &'a CodeMode,
    rt: &'a Rt,
    global: &'a Env,
    builtins: &'a Env,
    store: Option<&'a dyn SessionStore>,
    objects: Vec<Json>,
    objs: Vec<Option<Obj>>,
    scopes: Vec<Json>,
    scope_cache: HashMap<usize, Env>,
    syms: HashMap<String, Sym>,
    builtin_fns: HashMap<String, Obj>,
    materialized: bool,
}

impl<'a> Decoder<'a> {
    fn new(
        runtime: &'a CodeMode,
        rt: &'a Rt,
        global: &'a Env,
        builtins: &'a Env,
        store: Option<&'a dyn SessionStore>,
        objects: Vec<Json>,
        scopes: Vec<Json>,
    ) -> Decoder<'a> {
        fn walk(
            prefix: &str,
            obj: &Obj,
            map: &mut HashMap<String, Obj>,
        ) {
            for (key, slot) in obj.0.props.borrow().iter() {
                let Slot::Data { value, .. } = slot else { continue };
                let Value::Object(f) = value else { continue };
                if matches!(f.kind(), ObjKind::Function(_)) {
                    if let Some(k) = key.as_str() {
                        map.entry(format!("{prefix}.{}", k.to_rust()))
                            .or_insert_with(|| f.clone());
                    }
                }
            }
        }
        let mut builtin_fns: HashMap<String, Obj> = HashMap::new();
        for (name, proto) in builtin_protos(rt) {
            walk(&name, &proto, &mut builtin_fns);
        }
        {
            let vars = builtins.vars.borrow();
            for (name, binding) in vars.iter() {
                if let Value::Object(f) = &binding.value {
                    if matches!(f.kind(), ObjKind::Function(_)) {
                        builtin_fns
                            .entry(format!("global.{name}"))
                            .or_insert_with(|| f.clone());
                    }
                }
            }
        }
        Decoder {
            runtime,
            rt,
            global,
            builtins,
            store,
            objs: vec![None; objects.len()],
            objects,
            scopes,
            scope_cache: HashMap::new(),
            syms: HashMap::new(),
            builtin_fns,
            materialized: false,
        }
    }

    fn builtin_proto(&self, name: &str) -> Result<Obj, String> {
        for (n, obj) in builtin_protos(self.rt) {
            if n == name {
                return Ok(obj);
            }
        }
        Err(format!("unknown builtin prototype {name} in REPL snapshot"))
    }

    fn sym(&mut self, desc: &str) -> Result<Sym, String> {
        if let Some(s) = self.syms.get(desc) {
            return Ok(*s);
        }
        let s = match desc {
            "Symbol(Symbol.iterator)" => Sym::Iterator,
            "Symbol(Symbol.asyncIterator)" => Sym::AsyncIterator,
            "Symbol(Symbol.toPrimitive)" => Sym::ToPrimitive,
            "Symbol(Symbol.toStringTag)" => Sym::ToStringTag,
            other => return Err(format!("unknown symbol {other} in REPL snapshot")),
        };
        self.syms.insert(desc.to_string(), s);
        Ok(s)
    }

    fn scope(&mut self, scope_ref: &Json) -> Result<Env, String> {
        if scope_ref.get("g").is_some() {
            return Ok(self.global.clone());
        }
        if scope_ref.get("none").is_some() {
            return Ok(self.builtins.clone());
        }
        let id = scope_ref
            .get("id")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| "bad scope reference in REPL snapshot".to_string())? as usize;
        if let Some(env) = self.scope_cache.get(&id) {
            return Ok(env.clone());
        }
        let node = self
            .scopes
            .get(id)
            .cloned()
            .ok_or_else(|| "scope id out of range in REPL snapshot".to_string())?;
        let parent_ref = node.get("p").cloned().unwrap_or_else(|| json!({"none": 1}));
        let parent = self.scope(&parent_ref)?;
        let env = new_env(Some(&parent));
        self.scope_cache.insert(id, env.clone());
        if let Some(vars) = node.get("vars").and_then(|v| v.as_object()) {
            for (name, entry) in vars {
                let m = entry.get("m").and_then(|v| v.as_bool()).unwrap_or(false);
                let i = entry.get("i").and_then(|v| v.as_bool()).unwrap_or(true);
                let vref = entry.get("v").cloned().unwrap_or_else(|| json!({"u": 0}));
                let value = self.value(&vref)?;
                env.set_binding(
                    Rc::from(name.as_str()),
                    Binding {
                        mutable: m,
                        value,
                        initialized: i,
                    },
                );
            }
        }
        Ok(env)
    }

    fn value(&mut self, vref: &Json) -> Result<Value, String> {
        let obj = vref.as_object().ok_or("bad value reference in REPL snapshot")?;
        if obj.contains_key("u") {
            Ok(Value::Undefined)
        } else if obj.contains_key("null") {
            Ok(Value::Null)
        } else if let Some(b) = obj.get("b") {
            Ok(Value::Bool(b.as_bool().unwrap_or(false)))
        } else if let Some(n) = obj.get("n") {
            let bits = n.as_u64().ok_or("bad number in REPL snapshot")?;
            Ok(Value::Number(f64::from_bits(bits)))
        } else if let Some(bi) = obj.get("bi") {
            let text = bi.as_str().ok_or("bad bigint in REPL snapshot")?;
            let parsed: num_bigint::BigInt = text
                .parse()
                .map_err(|_| "bad bigint digits in REPL snapshot".to_string())?;
            Ok(Value::BigInt(Rc::new(parsed)))
        } else if let Some(s) = obj.get("s") {
            Ok(Value::String(dec_jsstr(
                s.as_str().ok_or("bad string in REPL snapshot")?,
            )?))
        } else if let Some(s) = obj.get("sym") {
            Ok(Value::Symbol(
                self.sym(s.as_str().ok_or("bad symbol in REPL snapshot")?)?,
            ))
        } else if let Some(path) = obj.get("bf").and_then(|v| v.as_str()) {
            match self.builtin_fns.get(path) {
                Some(o) => Ok(Value::Object(o.clone())),
                None => Err(format!("unknown builtin function {path} in REPL snapshot")),
            }
        } else if let Some(name) = obj.get("bp").and_then(|v| v.as_str()) {
            Ok(Value::Object(self.builtin_proto(name)?))
        } else if let Some(hash) = obj.get("sk").and_then(|v| v.as_str()) {
            let store = self
                .store
                .ok_or_else(|| "REPL snapshot needs a store for spilled bindings".to_string())?;
            let bytes = store.get(hash)?;
            self.decode_value_alone(&bytes)
        } else if let Some(id) = obj.get("o").and_then(|v| v.as_u64()) {
            let id = id as usize;
            self.materialize_all()?;
            match self.objs.get(id).cloned().flatten() {
                Some(o) => Ok(Value::Object(o)),
                None => Err("unmaterialized object in REPL snapshot".into()),
            }
        } else {
            Err("unknown value reference in REPL snapshot".into())
        }
    }

    fn decode_value_alone(&mut self, bytes: &[u8]) -> Result<Value, String> {
        // A spill blob is its own graph document; decode with a sub-decoder sharing
        // this runtime/global (object identity across the spill boundary is not
        // preserved — same limitation upstream's per-binding unload has).
        let doc: Json = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        let objects = doc
            .get("objects")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let scopes = doc
            .get("scopes")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let mut sub = Decoder::new(
            self.runtime,
            self.rt,
            self.global,
            self.builtins,
            self.store,
            objects,
            scopes,
        );
        let vref = doc.get("value").cloned().unwrap_or_else(|| json!({"u": 0}));
        sub.value(&vref)
    }

    fn materialize_all(&mut self) -> Result<(), String> {
        if self.materialized {
            return Ok(());
        }
        self.materialized = true;
        // Shells first (dependency-free), then closures, then fill.
        for i in 0..self.objects.len() {
            if self.objs[i].is_none() {
                let shell = self.make_shell(i)?;
                self.objs[i] = Some(shell);
            }
        }
        for i in 0..self.objects.len() {
            let node = self.objects[i].clone();
            if node.get("k").and_then(|v| v.as_str()) == Some("function") {
                let src = node
                    .get("src")
                    .and_then(|v| v.as_str())
                    .ok_or("function node without source")?
                    .to_string();
                let env_ref = node.get("env").cloned().ok_or("function node without env")?;
                let env = self.scope(&env_ref)?;
                let code = format!("({src})");
                let value = self
                    .runtime
                    .repl_eval_value(self.rt, &env, &code)
                    .map_err(|e| format!("restoring REPL closure failed: {e}"))?;
                let Value::Object(f) = value else {
                    return Err("restored closure source did not produce a function".into());
                };
                self.objs[i] = Some(f);
            }
        }
        for i in 0..self.objects.len() {
            let node = self.objects[i].clone();
            let obj = self.objs[i].clone().ok_or("missing object shell")?;
            self.fill(&node, &obj)?;
        }
        Ok(())
    }

    fn make_shell(&mut self, id: usize) -> Result<Obj, String> {
        let node = &self.objects[id];
        let kind = node
            .get("k")
            .and_then(|v| v.as_str())
            .ok_or("object node without kind")?;
        Ok(match kind {
            "ordinary" => Obj::new(None, ObjKind::Ordinary),
            "error" => Obj::new(
                None,
                ObjKind::Error(std::cell::RefCell::new(None)),
            ),
            "array" => {
                let attrs = attrs_from(node.get("attrs"));
                Obj::new(
                    None,
                    ObjKind::Array(RefCell::new(crate::object::ArrayData {
                        items: Vec::new(),
                        elements: attrs,
                    })),
                )
            }
            "date" => {
                let ms = node
                    .get("ms")
                    .and_then(|v| v.as_u64())
                    .map(f64::from_bits)
                    .unwrap_or(0.0);
                Obj::new(None, ObjKind::Date(std::cell::Cell::new(ms)))
            }
            "regexp" => {
                let src = node.get("src").and_then(|v| v.as_str()).unwrap_or("");
                let flags = node.get("flags").and_then(|v| v.as_str()).unwrap_or("");
                let pattern = JsStr::from(src);
                let flag_units: Vec<u16> = flags.encode_utf16().collect();
                let data = crate::stdlib::regexp::RegExpData::new(&pattern, &flag_units)
                    .map_err(|e| format!("restoring REPL RegExp failed: {e:?}"))?;
                if let Some(last) = node.get("last").and_then(|v| v.as_u64()) {
                    data.set_last_index(f64::from_bits(last));
                }
                Obj::new(None, ObjKind::RegExp(data))
            }
            "map" => Obj::new(
                None,
                ObjKind::Map(RefCell::new(MapData {
                    entries: Vec::new(),
                    index: HashMap::new(),
                    live: 0,
                })),
            ),
            "set" => Obj::new(
                None,
                ObjKind::Set(RefCell::new(MapData {
                    entries: Vec::new(),
                    index: HashMap::new(),
                    live: 0,
                })),
            ),
            "bytes" => {
                let data_b64 = node.get("data").and_then(|v| v.as_str()).unwrap_or("");
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(data_b64)
                    .map_err(|e| format!("bad bytes payload in REPL snapshot: {e}"))?;
                let node_flag = node.get("node").and_then(|v| v.as_bool()).unwrap_or(false);
                if node_flag {
                    Obj::new(None, ObjKind::Bytes(BytesData::node(bytes)))
                } else {
                    Obj::new(None, ObjKind::Bytes(BytesData::new(bytes)))
                }
            }
            "function" => Obj::new(
                None,
                ObjKind::Function(FuncKind::native(
                    crate::interp::function::NativeFn {
                        call: Rc::new(|_, _, _, _| {
                            crate::interp::function::NResult::Ready(Ok(Value::Undefined))
                        }),
                        construct: None,
                        callback: true,
                    },
                    0,
                )),
            ),
            other => return Err(format!("unknown object kind {other} in REPL snapshot")),
        })
    }

    fn fill(&mut self, node: &Json, obj: &Obj) -> Result<(), String> {
        // Prototype.
        if let Some(p) = node.get("p") {
            let proto = if p.get("none").is_some() {
                None
            } else if let Some(name) = p.get("builtin").and_then(|v| v.as_str()) {
                Some(self.builtin_proto(name)?)
            } else if let Some(pid) = p.get("id").and_then(|v| v.as_u64()) {
                let pid = pid as usize;
                self.objs.get(pid).cloned().flatten()
            } else {
                None
            };
            *obj.0.proto.borrow_mut() = proto;
        }
        if let Some(x) = node.get("x").and_then(|v| v.as_bool()) {
            obj.0.extensible.set(x);
        }
        // Kind data.
        match obj.kind().clone() {
            ObjKind::Array(cell) => {
                let mut items = Vec::new();
                if let Some(arr) = node.get("items").and_then(|v| v.as_array()) {
                    for item in arr {
                        if item.is_null() {
                            items.push(None);
                        } else {
                            items.push(Some(self.value(item)?));
                        }
                    }
                }
                cell.borrow_mut().items = items;
            }
            ObjKind::Map(cell) => {
                if let Some(entries) = node.get("entries").and_then(|v| v.as_array()) {
                    for e in entries {
                        let pair = e.as_array().ok_or("bad map entry in REPL snapshot")?;
                        if pair.len() != 2 {
                            return Err("bad map entry in REPL snapshot".into());
                        }
                        let k = self.value(&pair[0])?;
                        let v = self.value(&pair[1])?;
                        cell.borrow_mut().set(k, v);
                    }
                }
            }
            ObjKind::Set(cell) => {
                if let Some(entries) = node.get("entries").and_then(|v| v.as_array()) {
                    for e in entries {
                        let v = self.value(e)?;
                        cell.borrow_mut().set(v.clone(), v);
                    }
                }
            }
            _ => {}
        }
        // Properties.
        if let Some(props) = node.get("props").and_then(|v| v.as_array()) {
            for prop in props {
                let entry = prop.as_array().ok_or("bad property in REPL snapshot")?;
                if entry.len() < 4 {
                    return Err("bad property in REPL snapshot".into());
                }
                let tag = entry[0].as_str().ok_or("bad property tag")?;
                let key = self.prop_key(&entry[1])?;
                match tag {
                    "d" => {
                        let value = self.value(&entry[2])?;
                        let attrs = attrs_from(Some(&entry[3]));
                        match &obj.0.kind {
                            ObjKind::Array(_) => {
                                crate::object::define(obj, key, value, attrs);
                            }
                            _ => {
                                obj.0.props.borrow_mut().insert(
                                    key,
                                    Slot::Data {
                                        value,
                                        attrs,
                                    },
                                );
                            }
                        }
                    }
                    "a" => {
                        let get = if entry[2].is_null() {
                            None
                        } else {
                            Some(self.value(&entry[2])?)
                        };
                        let set = if entry[3].is_null() {
                            None
                        } else {
                            Some(self.value(&entry[3])?)
                        };
                        let enumerable = entry.get(4).and_then(|v| v.as_bool()).unwrap_or(false);
                        let configurable = entry.get(5).and_then(|v| v.as_bool()).unwrap_or(true);
                        obj.0.props.borrow_mut().insert(
                            key,
                            Slot::JsAccessor {
                                get,
                                set,
                                enumerable,
                                configurable,
                            },
                        );
                    }
                    other => return Err(format!("unknown property tag {other}")),
                }
            }
        }
        Ok(())
    }

    fn prop_key(&mut self, enc: &Json) -> Result<PropKey, String> {
        if let Some(s) = enc.get("s").and_then(|v| v.as_str()) {
            Ok(PropKey::Str(dec_jsstr(s)?))
        } else if let Some(s) = enc.get("sym").and_then(|v| v.as_str()) {
            Ok(PropKey::Sym(self.sym(s)?))
        } else {
            Err("bad property key in REPL snapshot".into())
        }
    }
}

fn attrs_from(v: Option<&Json>) -> Attributes {
    let get = |i: usize, dflt: bool| {
        v.and_then(|a| a.as_array())
            .and_then(|arr| arr.get(i))
            .and_then(|x| x.as_bool())
            .unwrap_or(dflt)
    };
    Attributes {
        writable: get(0, true),
        enumerable: get(1, true),
        configurable: get(2, true),
    }
}

fn decode_snapshot(
    runtime: &CodeMode,
    rt: &Rt,
    global: &Env,
    builtins: &Env,
    bytes: &[u8],
    store: Option<&dyn SessionStore>,
) -> Result<Restored, String> {
    let doc: Json =
        serde_json::from_slice(bytes).map_err(|e| format!("bad REPL snapshot: {e}"))?;
    if doc.get("format").and_then(|v| v.as_u64()) != Some(1) {
        return Err("unsupported REPL snapshot format".into());
    }
    let objects = doc
        .get("objects")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let scopes = doc
        .get("scopes")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut dec = Decoder::new(runtime, rt, global, builtins, store, objects, scopes);
    dec.materialize_all()?;
    let mut last_cells = HashMap::new();
    let bindings = doc
        .get("bindings")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    for (name, entry) in &bindings {
        let m = entry.get("m").and_then(|v| v.as_bool()).unwrap_or(false);
        let i = entry.get("i").and_then(|v| v.as_bool()).unwrap_or(true);
        let last = entry.get("last").and_then(|v| v.as_u64()).unwrap_or(0);
        last_cells.insert(name.clone(), last);
        let vref = if let Some(hash) = entry.get("sk").and_then(|v| v.as_str()) {
            json!({"sk": hash})
        } else {
            entry.get("v").cloned().unwrap_or_else(|| json!({"u": 0}))
        };
        let value = dec.value(&vref)?;
        global.set_binding(
            Rc::from(name.as_str()),
            Binding {
                mutable: m,
                value,
                initialized: i,
            },
        );
    }
    // Spilled bindings restored from the store are live again in this session.
    let cell_counter = doc
        .get("cell_counter")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    Ok(Restored {
        cell_counter,
        last_cells,
    })
}

// ---------------------------------------------------------------------------
// Closure source printer
// ---------------------------------------------------------------------------

fn quote_units(units: &[u16]) -> String {
    let mut out = String::with_capacity(units.len() + 2);
    out.push('"');
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        match u {
            0x22 => out.push_str("\\\""),
            0x5C => out.push_str("\\\\"),
            0x0A => out.push_str("\\n"),
            0x0D => out.push_str("\\r"),
            0x09 => out.push_str("\\t"),
            0x08 => out.push_str("\\b"),
            0x0C => out.push_str("\\f"),
            0x0B => out.push_str("\\v"),
            0x00 => out.push_str("\\0"),
            0x20..=0x7E => out.push(u as u8 as char),
            _ => {
                // Try a valid surrogate pair first.
                if (0xD800..0xDC00).contains(&u)
                    && i + 1 < units.len()
                    && (0xDC00..0xE000).contains(&units[i + 1])
                {
                    let pair = ((u as u32 - 0xD800) << 10) + (units[i + 1] as u32 - 0xDC00) + 0x10000;
                    if let Some(c) = char::from_u32(pair) {
                        out.push(c);
                        i += 2;
                        continue;
                    }
                }
                out.push_str(&format!("\\u{u:04X}"));
            }
        }
        i += 1;
    }
    out.push('"');
    out
}

fn raw_template(units: &[u16]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        if (0xD800..0xDC00).contains(&u)
            && i + 1 < units.len()
            && (0xDC00..0xE000).contains(&units[i + 1])
        {
            let pair = ((u as u32 - 0xD800) << 10) + (units[i + 1] as u32 - 0xDC00) + 0x10000;
            if let Some(c) = char::from_u32(pair) {
                out.push(c);
                i += 2;
                continue;
            }
        }
        if u < 0x80 && (u as u8).is_ascii_graphic() || u == 0x20 {
            out.push(u as u8 as char);
        } else {
            out.push_str(&format!("\\u{u:04X}"));
        }
        i += 1;
    }
    out
}

/// Prints a closure's function as source an expression parser accepts anywhere a
/// function expression is legal. Every compound expression is fully
/// parenthesized, so precedence never needs tracking. Constructs outside the
/// printer's coverage fail the snapshot.
pub fn print_function(f: &Function) -> Result<String, String> {
    let params: Vec<String> = f.params.iter().map(print_pat).collect::<Result<_, _>>()?;
    let body = match &f.body {
        FunctionBody::Block(block) => print_block(block)?,
        FunctionBody::Expr(expr) => format!("({})", print_expr(expr)?),
    };
    let name = f.id.as_ref().map(|i| i.name.to_string()).unwrap_or_default();
    let async_kw = if f.is_async { "async " } else { "" };
    let gen_kw = if f.is_generator { "*" } else { "" };
    Ok(match f.kind {
        FunctionKind::Arrow => {
            format!("{async_kw}({params}) => {body}", params = params.join(", "))
        }
        _ => {
            if f.is_generator {
                format!(
                    "{async_kw}function{gen_kw} {name}({params}) {body}",
                    params = params.join(", ")
                )
            } else if name.is_empty() {
                format!("{async_kw}function({params}) {body}", params = params.join(", "))
            } else {
                format!(
                    "{async_kw}function {name}({params}) {body}",
                    params = params.join(", ")
                )
            }
        }
    })
}

fn print_block(block: &crate::ast::Block) -> Result<String, String> {
    let mut out = String::from("{");
    for stmt in &block.body {
        out.push_str(&print_stmt(stmt)?);
        out.push('\n');
    }
    out.push('}');
    Ok(out)
}

fn print_stmt_as_block(stmt: &Stmt) -> Result<String, String> {
    Ok(format!("{{{}}}", print_stmt(stmt)?))
}

fn print_var_decl(decl: &crate::ast::VarDecl) -> Result<String, String> {
    let mut parts = Vec::new();
    for d in &decl.declarations {
        let pat = print_pat(&d.id)?;
        match &d.init {
            Some(init) => parts.push(format!("{pat} = {}", print_expr(init)?)),
            None => parts.push(pat),
        }
    }
    Ok(format!("{} {}", decl.kind.as_str(), parts.join(", ")))
}

fn print_stmt(stmt: &Stmt) -> Result<String, String> {
    Ok(match stmt {
        Stmt::Expr { expr, .. } => format!("{};", print_expr(expr)?),
        Stmt::Block(block) => print_block(block)?,
        Stmt::Empty(_) => ";".into(),
        Stmt::Return { argument, .. } => match argument {
            Some(a) => format!("return {};", print_expr(a)?),
            None => "return;".into(),
        },
        Stmt::Labeled { label, body, .. } => {
            format!("{}: {}", label.name, print_stmt(body)?)
        }
        Stmt::Break { label, .. } => match label {
            Some(l) => format!("break {};", l.name),
            None => "break;".into(),
        },
        Stmt::Continue { label, .. } => match label {
            Some(l) => format!("continue {};", l.name),
            None => "continue;".into(),
        },
        Stmt::If {
            test,
            consequent,
            alternate,
            ..
        } => {
            let head = format!("if ({}) {}", print_expr(test)?, print_stmt_as_block(consequent)?);
            match alternate {
                Some(alt) => format!("{head} else {}", print_stmt_as_block(alt)?),
                None => head,
            }
        }
        Stmt::Switch {
            discriminant,
            cases,
            ..
        } => {
            let mut out = format!("switch ({}) {{", print_expr(discriminant)?);
            for case in cases {
                match &case.test {
                    Some(t) => out.push_str(&format!("case {}:", print_expr(t)?)),
                    None => out.push_str("default:"),
                }
                for s in &case.consequent {
                    out.push_str(&print_stmt(s)?);
                }
            }
            out.push('}');
            out
        }
        Stmt::Throw { argument, .. } => format!("throw {};", print_expr(argument)?),
        Stmt::Try {
            block,
            handler,
            finalizer,
            ..
        } => {
            let mut out = format!("try {}", print_block(block)?);
            if let Some(h) = handler {
                match &h.param {
                    Some(p) => out.push_str(&format!(" catch ({}) {}", print_pat(p)?, print_block(&h.body)?)),
                    None => out.push_str(&format!(" catch {}", print_block(&h.body)?)),
                }
            }
            if let Some(fin) = finalizer {
                out.push_str(&format!(" finally {}", print_block(fin)?));
            }
            out
        }
        Stmt::While { test, body, .. } => {
            format!("while ({}) {}", print_expr(test)?, print_stmt_as_block(body)?)
        }
        Stmt::DoWhile { body, test, .. } => {
            format!("do {} while ({});", print_stmt_as_block(body)?, print_expr(test)?)
        }
        Stmt::For { init, test, update, body, .. } => {
            let init_s = match init {
                None => String::new(),
                Some(crate::ast::ForInit::Var(d)) => print_var_decl(d)?,
                Some(crate::ast::ForInit::Expr(e)) => print_expr(e)?,
            };
            let test_s = test.as_ref().map(|t| print_expr(t)).transpose()?.unwrap_or_default();
            let upd_s = update.as_ref().map(|u| print_expr(u)).transpose()?.unwrap_or_default();
            format!("for ({init_s}; {test_s}; {upd_s}) {}", print_stmt_as_block(body)?)
        }
        Stmt::ForIn { left, right, body, .. } => {
            let l = print_head(left)?;
            format!("for ({l} in {}) {}", print_expr(right)?, print_stmt_as_block(body)?)
        }
        Stmt::ForOf { left, right, is_await, body, .. } => {
            let l = print_head(left)?;
            let kw = if *is_await { "for await" } else { "for" };
            format!("{kw} ({l} of {}) {}", print_expr(right)?, print_stmt_as_block(body)?)
        }
        Stmt::FunctionDecl(f) => print_function(f)?,
        Stmt::VarDecl(d) => format!("{};", print_var_decl(d)?),
        Stmt::ClassDecl(_) => {
            return Err("classes cannot be persisted in a REPL snapshot yet".into());
        }
        Stmt::Import(_) | Stmt::Export(_) => {
            return Err("imports/exports cannot be persisted in a REPL snapshot".into());
        }
        Stmt::Unsupported { .. } => {
            return Err("unsupported syntax cannot be persisted in a REPL snapshot".into());
        }
    })
}

fn print_head(head: &crate::ast::ForHead) -> Result<String, String> {
    use crate::ast::ForHead;
    Ok(match head {
        ForHead::Var(d) => print_var_decl(d)?,
        ForHead::Pat(p) => print_pat(p)?,
    })
}

fn print_pat(pat: &Pat) -> Result<String, String> {
    Ok(match pat {
        Pat::Ident(i) => i.name.to_string(),
        Pat::Member(m) => print_member(m)?,
        Pat::Object { properties, .. } => {
            let mut parts = Vec::new();
            for prop in properties {
                use crate::ast::ObjectPatMember;
                match prop {
                    ObjectPatMember::Rest { argument, .. } => {
                        parts.push(format!("...{}", print_pat(argument)?));
                    }
                    ObjectPatMember::Prop(p) => {
                        let key = print_ast_prop_key(&p.key)?;
                        let value = print_pat(&p.value)?;
                        if p.shorthand {
                            parts.push(key);
                        } else {
                            parts.push(format!("{key}: {value}"));
                        }
                    }
                }
            }
            format!("{{{}}}", parts.join(", "))
        }
        Pat::Array { elements, .. } => {
            let mut parts = Vec::new();
            for e in elements {
                match e {
                    Some(p) => parts.push(print_pat(p)?),
                    None => parts.push(String::new()),
                }
            }
            format!("[{}]", parts.join(", "))
        }
        Pat::Rest { argument, .. } => format!("...{}", print_pat(argument)?),
        Pat::Assign { left, right, .. } => {
            format!("{} = {}", print_pat(left)?, print_expr(right)?)
        }
    })
}

fn print_ast_prop_key(key: &AstPropKey) -> Result<String, String> {
    Ok(match key {
        AstPropKey::Ident(i) => i.name.to_string(),
        AstPropKey::Lit(l) => print_lit(l)?,
        AstPropKey::Computed(e) => format!("[{}]", print_expr(e)?),
        AstPropKey::Private(_) => {
            return Err("private names cannot be persisted in a REPL snapshot".into());
        }
    })
}

fn print_lit(lit: &Lit) -> Result<String, String> {
    Ok(match &lit.value {
        LitValue::Null => "null".into(),
        LitValue::Bool(b) => b.to_string(),
        LitValue::Number(n) => {
            if n.is_nan() {
                "NaN".into()
            } else if *n == f64::INFINITY {
                "Infinity".into()
            } else if *n == f64::NEG_INFINITY {
                "(-Infinity)".into()
            } else {
                crate::number::to_string(*n)
            }
        }
        LitValue::String(units) => quote_units(units),
        LitValue::Regex { pattern, flags } => format!("/{pattern}/{flags}"),
        LitValue::BigInt(digits) => format!("{digits}n"),
    })
}

fn print_template(t: &Template) -> Result<String, String> {
    let mut out = String::from("`");
    for (i, quasi) in t.quasis.iter().enumerate() {
        out.push_str(&raw_template(&quasi.raw));
        if i < t.expressions.len() {
            out.push_str("${");
            out.push_str(&print_expr(&t.expressions[i])?);
            out.push('}');
        }
    }
    out.push('`');
    Ok(out)
}

fn print_member(m: &crate::ast::Member) -> Result<String, String> {
    use crate::ast::MemberProp;
    let obj = print_expr(&m.object)?;
    let opt = if m.optional { "?." } else { "." };
    Ok(match &m.property {
        MemberProp::Ident(i) => format!("({obj}){opt}{}", i.name),
        MemberProp::Computed(e) => format!("({obj}){}[{}]", if m.optional { "?." } else { "" }, print_expr(e)?),
        MemberProp::Private(_) => {
            return Err("private members cannot be persisted in a REPL snapshot".into());
        }
    })
}

fn print_args(args: &[crate::ast::ExprOrSpread]) -> Result<String, String> {
    let mut parts = Vec::new();
    for a in args {
        use crate::ast::ExprOrSpread;
        match a {
            ExprOrSpread::Expr(e) => parts.push(print_expr(e)?),
            ExprOrSpread::Spread { argument, .. } => {
                parts.push(format!("...{}", print_expr(argument)?));
            }
        }
    }
    Ok(parts.join(", "))
}

fn print_expr(expr: &Expr) -> Result<String, String> {
    Ok(match expr {
        Expr::Ident(i) => i.name.to_string(),
        Expr::Lit(l) => print_lit(l)?,
        Expr::This(_) => "this".into(),
        Expr::Array { elements, .. } => {
            let mut parts = Vec::new();
            for e in elements {
                use crate::ast::ExprOrSpread;
                match e {
                    None => parts.push(String::new()),
                    Some(ExprOrSpread::Expr(x)) => parts.push(print_expr(x)?),
                    Some(ExprOrSpread::Spread { argument, .. }) => {
                        parts.push(format!("...{}", print_expr(argument)?));
                    }
                }
            }
            format!("[{}]", parts.join(", "))
        }
        Expr::Object { properties, .. } => {
            let mut parts = Vec::new();
            for member in properties {
                use crate::ast::PropKind;
                match member {
                    ObjectMember::Spread { argument, .. } => {
                        parts.push(format!("...{}", print_expr(argument)?));
                    }
                    ObjectMember::Prop(p) => {
                        let key = print_ast_prop_key(&p.key)?;
                        if p.method || matches!(p.kind, PropKind::Get | PropKind::Set) {
                            let Expr::Function(f) = &p.value else {
                                return Err("method without function body in REPL printer".into());
                            };
                            let params: Vec<String> = f
                                .params
                                .iter()
                                .map(print_pat)
                                .collect::<Result<_, _>>()?;
                            let body = match &f.body {
                                FunctionBody::Block(b) => print_block(b)?,
                                FunctionBody::Expr(e) => format!("{{ return {}; }}", print_expr(e)?),
                            };
                            let kw = match p.kind {
                                PropKind::Get => "get ",
                                PropKind::Set => "set ",
                                PropKind::Init => "",
                            };
                            parts.push(format!("{kw}{key}({params}) {body}", params = params.join(", ")));
                        } else if p.shorthand {
                            parts.push(key);
                        } else {
                            parts.push(format!("{key}: {}", print_expr(&p.value)?));
                        }
                    }
                }
            }
            format!("{{{}}}", parts.join(", "))
        }
        Expr::Function(f) => format!("({})", print_function(f)?),
        Expr::Class(_) => {
            return Err("classes cannot be persisted in a REPL snapshot yet".into());
        }
        Expr::Template(t) => print_template(t)?,
        Expr::TaggedTemplate { tag, quasi, .. } => {
            format!("({}){}", print_expr(tag)?, print_template(quasi)?)
        }
        Expr::Member(m) => print_member(m)?,
        Expr::Super(_) => {
            return Err("super cannot be persisted in a REPL snapshot".into());
        }
        Expr::New { callee, arguments, .. } => {
            format!("(new {}({}))", print_expr(callee)?, print_args(arguments)?)
        }
        Expr::Call { callee, arguments, optional, .. } => {
            if *optional {
                format!("({})?.({})", print_expr(callee)?, print_args(arguments)?)
            } else {
                format!("({})({})", print_expr(callee)?, print_args(arguments)?)
            }
        }
        Expr::Update { op, prefix, argument, .. } => {
            let sym = match op {
                UpdateOp::Increment => "++",
                UpdateOp::Decrement => "--",
            };
            if *prefix {
                format!("({sym}{})", print_expr(argument)?)
            } else {
                format!("({}{sym})", print_expr(argument)?)
            }
        }
        Expr::Await { argument, .. } => format!("(await {})", print_expr(argument)?),
        Expr::Unary { op, argument, .. } => {
            let sym = match op {
                UnaryOp::Minus => "-",
                UnaryOp::Plus => "+",
                UnaryOp::Not => "!",
                UnaryOp::BitNot => "~",
                UnaryOp::Typeof => "typeof ",
                UnaryOp::Void => "void ",
                UnaryOp::Delete => "delete ",
            };
            format!("({sym}{})", print_expr(argument)?)
        }
        Expr::Binary { op, left, right, .. } => {
            format!("({} {} {})", print_expr(left)?, op.as_str(), print_expr(right)?)
        }
        Expr::Logical { op, left, right, .. } => {
            let sym = match op {
                LogicalOp::And => "&&",
                LogicalOp::Or => "||",
                LogicalOp::Nullish => "??",
            };
            format!("({} {} {})", print_expr(left)?, sym, print_expr(right)?)
        }
        Expr::Conditional { test, consequent, alternate, .. } => {
            format!(
                "({} ? {} : {})",
                print_expr(test)?,
                print_expr(consequent)?,
                print_expr(alternate)?
            )
        }
        Expr::Yield { argument, delegate, .. } => {
            let star = if *delegate { "*" } else { "" };
            match argument {
                Some(a) => format!("(yield{star} {})", print_expr(a)?),
                None => format!("(yield{star})"),
            }
        }
        Expr::Assign { op, left, right, .. } => {
            let sym = match op {
                crate::ast::AssignOp::Assign => "=".to_string(),
                crate::ast::AssignOp::Compound(b) => format!("{}=", b.as_str()),
                crate::ast::AssignOp::Logical(l) => match l {
                    LogicalOp::And => "&&=".into(),
                    LogicalOp::Or => "||=".into(),
                    LogicalOp::Nullish => "??=".into(),
                },
            };
            format!("({} {} {})", print_pat(left)?, sym, print_expr(right)?)
        }
        Expr::Sequence { expressions, .. } => {
            let parts: Vec<String> = expressions
                .iter()
                .map(print_expr)
                .collect::<Result<_, _>>()?;
            format!("({})", parts.join(", "))
        }
        Expr::Chain { expression, .. } => format!("({})", print_expr(expression)?),
        Expr::PrivateName(_) => {
            return Err("private names cannot be persisted in a REPL snapshot".into());
        }
        Expr::Import { .. } => {
            return Err("dynamic import cannot be persisted in a REPL snapshot".into());
        }
        Expr::Unsupported { .. } => {
            return Err("unsupported syntax cannot be persisted in a REPL snapshot".into());
        }
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codemode::ExecutionLimits;
    use crate::host::{Host, Json, ToolCallError};
    use crate::tool_runtime::{ToolDef, ToolEntry};
    use futures::future::BoxFuture;
    use serde_json::json;

    struct PingHost;
    impl Host for PingHost {
        fn call(
            &self,
            path: &str,
            input: Option<Json>,
        ) -> BoxFuture<'static, Result<Option<Json>, ToolCallError>> {
            let path = path.to_string();
            Box::pin(async move {
                match path.as_str() {
                    "ping" => {
                        let n = input
                            .as_ref()
                            .and_then(|v| v.get("n"))
                            .and_then(|v| v.as_f64())
                            .unwrap_or(0.0);
                        Ok(Some(json!({"out": n + 1.0})))
                    }
                    "pong" => Ok(Some(json!({"ok": true}))),
                    _ => Err(ToolCallError::failure("unknown tool")),
                }
            })
        }
    }

    fn runtime(with_pong: bool) -> CodeMode {
        let mut tools = vec![ToolEntry::Tool(
            ToolDef::new(
                "ping",
                "ping",
                json!({"type": "object", "properties": {"n": {"type": "number"}}, "required": ["n"]}),
            )
            .with_output(json!({"type": "object", "properties": {"out": {"type": "number"}}})),
        )];
        if with_pong {
            tools.push(ToolEntry::Tool(
                ToolDef::new("pong", "pong", json!({"type": "object", "properties": {}}))
                    .with_output(json!({"type": "object", "properties": {"ok": {"type": "boolean"}}})),
            ));
        }
        CodeMode::new(tools, Arc::new(PingHost), vec![], ExecutionLimits::default()).unwrap()
    }

    fn eval_ok(handle: &ReplSessionHandle, code: &str) -> CellOutcome {
        handle.eval_cell(code, &[]).expect("cell ran")
    }

    fn value_of(out: &CellOutcome) -> Json {
        match &out.result {
            ExecResult::Success { value, .. } => value.clone(),
            other => panic!("expected success, got {other:?}"),
        }
    }

    #[test]
    fn repl_bindings_survive_across_cells_warm() {
        let h = ReplSessionHandle::spawn(runtime(false), None).unwrap();
        let o1 = eval_ok(&h, "const x = 41; x + 1");
        assert_eq!(value_of(&o1), json!(42));
        let o2 = eval_ok(&h, "x + 1");
        assert_eq!(value_of(&o2), json!(42));
        let names: Vec<&str> = o2.bindings.iter().map(|b| b.name.as_str()).collect();
        assert!(names.contains(&"x"), "bindings: {names:?}");
        assert!(names.contains(&"globalThis"), "bindings: {names:?}");
    }

    #[test]
    fn repl_inputs_scoped_to_one_cell() {
        let h = ReplSessionHandle::spawn(runtime(false), None).unwrap();
        let o1 = h
            .eval_cell(
                "const keep = inputs.text; keep",
                &[("inputs".into(), json!({"text": "hello"}))],
            )
            .unwrap();
        assert_eq!(value_of(&o1), json!("hello"));
        let o2 = eval_ok(&h, "[keep, typeof inputs]");
        assert_eq!(value_of(&o2), json!(["hello", "undefined"]));
    }

    #[test]
    fn repl_snapshot_restores_bindings_and_closures() {
        let store = Arc::new(MemorySessionStore::new()) as Arc<dyn SessionStore>;
        let snap = {
            let h = ReplSessionHandle::spawn(runtime(false), None).unwrap();
            eval_ok(&h, "const old = 'x'.repeat(20000); const fn = async () => old.length + (await tools.ping({n: 4})).out; old.length");
            eval_ok(&h, "globalThis.x = 42; globalThis.fn = (n) => n * 2; globalThis.x");
            h.snapshot().expect("snapshot")
        };
        let h2 = ReplSessionHandle::spawn(runtime(true), Some((snap, store))).unwrap();
        let o = eval_ok(&h2, "await fn()");
        assert_eq!(value_of(&o), json!(20005));
        let o = eval_ok(&h2, "[old.length, (await tools.pong({})).ok, globalThis.x, globalThis.fn(21)]");
        assert_eq!(value_of(&o), json!([20000, true, 42, 42]));
    }

    #[test]
    fn repl_unload_spills_binding_and_restores_by_hash() {
        let store = Arc::new(MemorySessionStore::new()) as Arc<dyn SessionStore>;
        let h = ReplSessionHandle::spawn(runtime(false), None).unwrap();
        eval_ok(&h, "const big = 'y'.repeat(5000); big.length");
        let pairs = h.unload(&["big".to_string()], store.clone()).unwrap();
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].0, "big");
        let info = h.bindings().unwrap();
        let big = info.iter().find(|b| b.name == "big").expect("big binding");
        assert!(!big.loaded);
        assert_eq!(big.store_key.as_deref(), Some(pairs[0].1.as_str()));
        let snap = h.snapshot().unwrap();
        // Root snapshot references the hash; the 5000-char payload lives in the store.
        let text = String::from_utf8_lossy(&snap);
        assert!(text.contains(&pairs[0].1), "snapshot carries the store key");
        let h2 = ReplSessionHandle::spawn(runtime(false), Some((snap, store))).unwrap();
        let o = eval_ok(&h2, "big.length");
        assert_eq!(value_of(&o), json!(5000));
    }

    #[test]
    fn repl_globalthis_isolated_per_session() {
        let a = ReplSessionHandle::spawn(runtime(false), None).unwrap();
        let b = ReplSessionHandle::spawn(runtime(false), None).unwrap();
        eval_ok(&a, "globalThis.x = 1; globalThis.x");
        let o = eval_ok(&b, "typeof globalThis.x");
        assert_eq!(value_of(&o), json!("undefined"));
        let o = eval_ok(&a, "globalThis.x");
        assert_eq!(value_of(&o), json!(1));
    }

    #[test]
    fn repl_size_hint_by_kind() {
        let h = ReplSessionHandle::spawn(runtime(false), None).unwrap();
        let o = eval_ok(
            &h,
            "const s = 'abcde'; const arr = [1, 2, 3]; const m = new Map([[1, 2], [3, 4]]); const big = 'z'.repeat(600000); [s.length, arr.length]",
        );
        assert_eq!(value_of(&o), json!([5, 3]));
        let find = |name: &str| {
            o.bindings
                .iter()
                .find(|b| b.name == name)
                .unwrap_or_else(|| panic!("{name} in bindings"))
                .size_hint
        };
        assert_eq!(find("s"), 5);
        assert_eq!(find("arr"), 3);
        assert_eq!(find("m"), 2);
        assert!(find("big") >= 512 * 1024, "big hint {}", find("big"));
    }

    #[test]
    fn repl_snapshot_roundtrip_data_graph_shared_identity() {
        let store = Arc::new(MemorySessionStore::new()) as Arc<dyn SessionStore>;
        let snap = {
            let h = ReplSessionHandle::spawn(runtime(false), None).unwrap();
            let first = eval_ok(
                &h,
                "const shared = {v: 1}; const arr = [shared]; const when = new Date(123456); const m = new Map([['k', shared]]); const re = /ab+c/gi; const bi = 9007199254740993n; 1",
            );
            assert_eq!(value_of(&first), json!(1));
            h.snapshot().unwrap()
        };
        let h2 = ReplSessionHandle::spawn(runtime(false), Some((snap, store))).unwrap();
        let o = eval_ok(
            &h2,
            "[arr[0] === shared, arr.length === 1, m.get('k') === shared, when.getTime(), re.source, re.flags, bi.toString(), typeof shared]",
        );
        assert_eq!(
            value_of(&o),
            json!([true, true, true, 123456, "ab+c", "gi", "9007199254740993", "object"])
        );
    }

    #[test]
    fn repl_snapshot_rejects_unpersistable_native_function() {
        let h = ReplSessionHandle::spawn(runtime(false), None).unwrap();
        // A bound function is a native wrapper with no builtin path: unpersistable.
        // (Builtin natives like Array.prototype.map persist by path instead.)
        eval_ok(&h, "const bound = (function () { return 1; }).bind(null); 1");
        let err = h.snapshot().expect_err("native fn value must fail snapshot");
        assert!(err.contains("native functions cannot be persisted"), "{err}");
    }

    #[test]
    fn repl_redeclared_top_level_let_persists() {
        let h = ReplSessionHandle::spawn(runtime(false), None).unwrap();
        let o = eval_ok(&h, "let counter = 1; counter");
        assert_eq!(value_of(&o), json!(1));
        let o = eval_ok(&h, "counter = counter + 1; counter");
        assert_eq!(value_of(&o), json!(2));
    }
}
