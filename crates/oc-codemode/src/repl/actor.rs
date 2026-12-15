//! Dedicated REPL actor-thread lifecycle and evaluation loop.

use crate::ast::{Pat, Stmt};

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use serde_json::Value as Json;

use super::snapshot::{decode_snapshot, encode_snapshot, encode_value_alone};
use super::{ActorState, BindingInfo, CellOutcome, Msg, SessionStore, identity_of, size_hint};
use crate::codemode::CodeMode;
use crate::interp::{Binding, new_env, set_rt};
use crate::object::Obj;
use crate::value::Value;

pub(super) fn actor_main(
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
        match decode_snapshot(
            &runtime,
            &state.rt,
            &state.global,
            &state.builtins,
            &bytes,
            Some(store.as_ref()),
        ) {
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
            Msg::Unload {
                names,
                store,
                reply,
            } => {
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

#[cfg(all(
    feature = "bun-prototype",
    any(target_os = "macos", target_os = "linux")
))]
pub(super) fn bun_bindings(value: &serde_json::Value) -> Vec<BindingInfo> {
    // Ops return the outcome in `value`; binding lists ride either directly or
    // under `bindings` depending on the op (worker.ts writes both shapes).
    let source = if value.is_array() {
        value
    } else {
        value.get("bindings").unwrap_or(value)
    };
    let Some(items) = source.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            Some(BindingInfo {
                name: item.get("name")?.as_str()?.to_string(),
                cell_id: item.get("cellId")?.as_str().unwrap_or("").to_string(),
                last_cell: item.get("lastCell")?.as_u64().unwrap_or(0),
                size_hint: item.get("sizeHint")?.as_u64().unwrap_or(0) as usize,
                loaded: item.get("loaded")?.as_bool().unwrap_or(true),
                store_key: item
                    .get("storeKey")
                    .and_then(|v| v.as_str())
                    .map(String::from),
            })
        })
        .collect()
}
