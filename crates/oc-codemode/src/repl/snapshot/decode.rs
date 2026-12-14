//! Snapshot decoding: rebuilds scopes, objects, and functions from snapshot JSON into a fresh runtime.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use base64::Engine as _;
use serde_json::{Value as Json, json};

use super::{Restored, builtin_protos, dec_jsstr};
use crate::codemode::CodeMode;
use crate::interp::function::FuncKind;
use crate::interp::{Binding, Env, Rt, new_env};
use crate::object::{Attributes, BytesData, MapData, Obj, ObjKind, Slot};
use crate::repl::SessionStore;
use crate::value::{JsStr, PropKey, Sym, Value};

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
        fn walk(prefix: &str, obj: &Obj, map: &mut HashMap<String, Obj>) {
            for (key, slot) in obj.0.props.borrow().iter() {
                let Slot::Data { value, .. } = slot else {
                    continue;
                };
                let Value::Object(f) = value else { continue };
                if matches!(f.kind(), ObjKind::Function(_))
                    && let Some(k) = key.as_str()
                {
                    map.entry(format!("{prefix}.{}", k.to_rust()))
                        .or_insert_with(|| f.clone());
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
                if let Value::Object(f) = &binding.value
                    && matches!(f.kind(), ObjKind::Function(_))
                {
                    builtin_fns
                        .entry(format!("global.{name}"))
                        .or_insert_with(|| f.clone());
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
            .ok_or_else(|| "bad scope reference in REPL snapshot".to_string())?
            as usize;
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
        let obj = vref
            .as_object()
            .ok_or("bad value reference in REPL snapshot")?;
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
                let env_ref = node
                    .get("env")
                    .cloned()
                    .ok_or("function node without env")?;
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
            "error" => Obj::new(None, ObjKind::Error(std::cell::RefCell::new(None))),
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
        match obj.kind() {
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
                                obj.0
                                    .props
                                    .borrow_mut()
                                    .insert(key, Slot::Data { value, attrs });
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

pub(in crate::repl) fn decode_snapshot(
    runtime: &CodeMode,
    rt: &Rt,
    global: &Env,
    builtins: &Env,
    bytes: &[u8],
    store: Option<&dyn SessionStore>,
) -> Result<Restored, String> {
    let doc: Json = serde_json::from_slice(bytes).map_err(|e| format!("bad REPL snapshot: {e}"))?;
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
