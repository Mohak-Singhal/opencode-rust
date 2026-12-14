//! Snapshot encoding: walks the REPL heap from the global scope and writes scopes, objects, and values as JSON.

use std::collections::HashMap;
use std::rc::Rc;

use base64::Engine as _;
use serde_json::{Value as Json, json};

use super::{builtin_fn_paths, builtin_protos, enc_jsstr};
use crate::interp::function::FuncImpl;
use crate::interp::{Env, Rt};
use crate::object::{Obj, ObjKind, Slot};
use crate::repl::ActorState;
use crate::repl::printer::print_function;
use crate::value::{PropKey, Value};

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
                return Err(
                    "tool namespace references cannot be persisted in a REPL snapshot".into(),
                );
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
            if is_array
                && let Some(k) = key.as_str()
                && k.to_rust() == "length"
            {
                continue;
            }
            let key_enc = match key {
                PropKey::Str(s) => json!({"s": enc_jsstr(s)}),
                PropKey::Sym(s) => json!({"sym": s.description()}),
            };
            match slot {
                Slot::Data { value, attrs } => {
                    props.push(json!([
                        "d",
                        key_enc,
                        self.value(value)?,
                        [attrs.writable, attrs.enumerable, attrs.configurable]
                    ]));
                }
                Slot::LazyData { .. } => {
                    // Error.stack-style lazy slots are dropped (documented).
                    continue;
                }
                Slot::Accessor { .. } => {
                    return Err(
                        "native accessor properties cannot be persisted in a REPL snapshot".into(),
                    );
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

pub(in crate::repl) fn encode_snapshot(state: &ActorState) -> Result<Vec<u8>, String> {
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
    serde_json::to_vec(&doc).map_err(|e| e.to_string())
}

/// Encodes one binding value as a standalone graph document (for spill blobs).
pub(in crate::repl) fn encode_value_alone(
    rt: &Rt,
    global: &Env,
    builtins: &Env,
    value: &Value,
) -> Result<Vec<u8>, String> {
    let mut enc = Encoder::new(rt, global, builtins);
    let v = enc.value(value)?;
    let doc = json!({"format": 1, "value": v, "scopes": enc.scopes, "objects": enc.objects});
    serde_json::to_vec(&doc).map_err(|e| e.to_string())
}
