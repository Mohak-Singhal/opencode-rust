//! REPL heap snapshot encoding, decoding, and snapshot metadata inspection.

use super::*;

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
        .as_chunks::<2>()
        .0
        .iter()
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
            let Slot::Data { value, .. } = slot else {
                continue;
            };
            let Value::Object(f) = value else { continue };
            if matches!(f.kind(), ObjKind::Function(_))
                && let Some(k) = key.as_str()
            {
                map.entry(f.addr())
                    .or_insert_with(|| format!("{path_prefix}.{}", k.to_rust()));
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
            if let Value::Object(f) = &binding.value
                && matches!(f.kind(), ObjKind::Function(_))
            {
                map.entry(f.addr())
                    .or_insert_with(|| format!("global.{name}"));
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

pub(super) fn encode_snapshot(state: &ActorState) -> Result<Vec<u8>, String> {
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
pub(super) fn encode_value_alone(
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

pub(super) struct Restored {
    pub(super) cell_counter: u64,
    pub(super) last_cells: HashMap<String, u64>,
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

pub(super) fn decode_snapshot(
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

/// True if snapshot bytes represent a suspended mid-cell session
/// (upstream `isSuspendedSession`): parses the JSON header.
pub fn is_suspended_session(bytes: &[u8]) -> bool {
    let Ok(doc) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return false;
    };
    doc.get("header")
        .and_then(|h| h.get("session"))
        .and_then(|s| s.get("suspended"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// True if snapshot bytes are a psychoscript snapshot document (the JSON
/// `{format: 4, header, roots, records}` shape `CodeMode.toBytes` emits;
/// the Rust port's own serializer writes format 1): used to prove
/// Bun-backed REPL persistence stores upstream bytes.
pub fn is_psychoscript_snapshot(bytes: &[u8]) -> bool {
    let Ok(doc) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return false;
    };
    doc.get("format").and_then(|v| v.as_u64()) == Some(4)
        && doc.get("header").is_some()
        && doc.get("records").is_some()
        && doc.get("roots").is_some()
}

/// True if a suspended snapshot's pending cells contain `run_id`
/// (upstream `snapshotContainsRun`: roots[5] -> Map("cells") -> items runId).
pub fn snapshot_contains_run(bytes: &[u8], run_id: &str) -> bool {
    let Ok(doc) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return false;
    };
    let Some(records) = doc.get("records").and_then(|v| v.as_array()) else {
        return false;
    };
    let Some(pending_ref) = doc
        .get("roots")
        .and_then(|v| v.as_array())
        .and_then(|roots| roots.get(5))
        .and_then(|r| r.as_array())
    else {
        return false;
    };
    if pending_ref.first().and_then(|v| v.as_str()) != Some("r") {
        return false;
    }
    let Some(pending_idx) = pending_ref.get(1).and_then(|v| v.as_u64()) else {
        return false;
    };
    let Some(pending) = records.get(pending_idx as usize) else {
        return false;
    };
    if pending.get("t").and_then(|v| v.as_str()) != Some("Map") {
        return false;
    }
    let Some(entries) = pending.get("e").and_then(|v| v.as_array()) else {
        return false;
    };
    let mut cells_ref: Option<&serde_json::Value> = None;
    let mut i = 0;
    while i + 1 < entries.len() {
        if entries[i].as_str() == Some("cells") {
            cells_ref = Some(&entries[i + 1]);
            break;
        }
        i += 2;
    }
    let Some(cells_ref) = cells_ref.and_then(|v| v.as_array()) else {
        return false;
    };
    if cells_ref.first().and_then(|v| v.as_str()) != Some("r") {
        return false;
    }
    let Some(cells_idx) = cells_ref.get(1).and_then(|v| v.as_u64()) else {
        return false;
    };
    let Some(cells) = records.get(cells_idx as usize) else {
        return false;
    };
    if cells.get("t").and_then(|v| v.as_str()) != Some("Array") {
        return false;
    }
    let Some(items) = cells.get("v").and_then(|v| v.as_array()) else {
        return false;
    };
    for item_ref in items {
        let Some(item_ref) = item_ref.as_array() else {
            continue;
        };
        if item_ref.first().and_then(|v| v.as_str()) != Some("r") {
            continue;
        }
        let Some(item_idx) = item_ref.get(1).and_then(|v| v.as_u64()) else {
            continue;
        };
        let Some(item) = records.get(item_idx as usize) else {
            continue;
        };
        if item.get("t").and_then(|v| v.as_str()) != Some("Object") {
            continue;
        }
        let Some(item_entries) = item.get("e").and_then(|v| v.as_array()) else {
            continue;
        };
        let mut j = 0;
        while j + 1 < item_entries.len() {
            if item_entries[j].as_str() == Some("runId")
                && item_entries[j + 1].as_str() == Some(run_id)
            {
                return true;
            }
            j += 2;
        }
    }
    false
}
