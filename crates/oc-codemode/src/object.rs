//! The object model: own properties plus a prototype link, with one [`ObjKind`] per built-in kind of object.
//! Port of `interpreter/objects.ts`.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use indexmap::IndexMap;

use crate::interp::errors::{JsResult, PendingThrow, type_error};
use crate::interp::limits::check_array_length;
use crate::value::{JsStr, PropKey, Sym, Value};

mod properties;

pub use properties::{
    assign, define, define_accessor, define_data, define_js_accessor,
    define_js_accessor_enumerable, define_lazy_data, entries, enumerable_keys, get, get_own,
    get_str, get_with_receiver, has, has_own, has_prototype, index_key, js_accessor, keys, own,
    own_keys, parse_array_index, parse_array_index_key, record, reject_addition, remove, set,
    sym_key, to_uint8,
};

/// Property attributes, as in a JS property descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attributes {
    pub writable: bool,
    pub enumerable: bool,
    pub configurable: bool,
}

/// Ordinary assignment: writable, enumerable, configurable.
pub const DATA: Attributes = Attributes {
    writable: true,
    enumerable: true,
    configurable: true,
};
/// Built-in methods and `constructor`: writable and configurable but hidden from enumeration.
pub const HIDDEN: Attributes = Attributes {
    writable: true,
    enumerable: false,
    configurable: true,
};
/// Function `name` and `length`: read-only but deletable.
pub const READONLY: Attributes = Attributes {
    writable: false,
    enumerable: false,
    configurable: true,
};
/// Constants such as `Math.PI` and a constructor's `prototype`.
pub const FROZEN: Attributes = Attributes {
    writable: false,
    enumerable: false,
    configurable: false,
};

pub type Getter = Rc<dyn Fn(&Value) -> JsResult<Value>>;
pub type Setter = Rc<dyn Fn(&Value, Value) -> JsResult<()>>;

/// One own property: a data slot or a native accessor pair.
#[derive(Clone)]
pub enum Slot {
    Data {
        value: Value,
        attrs: Attributes,
    },
    /// A data property whose value is computed exactly once on first read, used by Error.stack.
    LazyData {
        value: Rc<RefCell<LazyData>>,
        attrs: Attributes,
    },
    Accessor {
        get: Option<Getter>,
        set: Option<Setter>,
        enumerable: bool,
        configurable: bool,
    },
    /// An accessor implemented by a Code Mode function; the evaluator invokes it asynchronously with the receiver.
    JsAccessor {
        get: Option<Value>,
        set: Option<Value>,
        enumerable: bool,
        configurable: bool,
    },
}

pub struct LazyData {
    pub error: Obj,
    pub trace: String,
    pub value: Option<Value>,
}

impl LazyData {
    fn read(&mut self) -> Value {
        if let Some(value) = &self.value {
            return value.clone();
        }
        let mut stack = crate::interp::globals::error_to_string(&self.error);
        stack.push_str(&self.trace);
        let value = Value::str(&stack);
        self.value = Some(value.clone());
        value
    }
    fn write(&mut self, value: Value) {
        self.trace.clear();
        self.value = Some(value);
    }
}

impl Slot {
    pub fn enumerable(&self) -> bool {
        match self {
            Slot::Data { attrs, .. } => attrs.enumerable,
            Slot::LazyData { attrs, .. } => attrs.enumerable,
            Slot::Accessor { enumerable, .. } => *enumerable,
            Slot::JsAccessor { enumerable, .. } => *enumerable,
        }
    }
    pub fn configurable(&self) -> bool {
        match self {
            Slot::Data { attrs, .. } => attrs.configurable,
            Slot::LazyData { attrs, .. } => attrs.configurable,
            Slot::Accessor { configurable, .. } => *configurable,
            Slot::JsAccessor { configurable, .. } => *configurable,
        }
    }
    pub fn writable_data(&self) -> Option<bool> {
        match self {
            Slot::Data { attrs, .. } => Some(attrs.writable),
            Slot::LazyData { attrs, .. } => Some(attrs.writable),
            Slot::Accessor { .. } | Slot::JsAccessor { .. } => None,
        }
    }
}

pub struct ArrayData {
    /// `None` is a hole.
    pub items: Vec<Option<Value>>,
    /// The attributes every live element shares; `seal` and `freeze` narrow them since elements have no slots.
    pub elements: Attributes,
}

/// A `Uint8Array` view over a shared buffer (`subarray` shares bytes). `node` marks a Node `Buffer` (2.3.1, #64365):
/// a Uint8Array whose text conversions default to UTF-8 and which crosses to the host as a Buffer.
#[derive(Clone)]
pub struct BytesData {
    pub buffer: Rc<RefCell<Vec<u8>>>,
    pub offset: usize,
    pub length: usize,
    pub node: bool,
}

impl BytesData {
    pub fn new(bytes: Vec<u8>) -> BytesData {
        let length = bytes.len();
        BytesData {
            buffer: Rc::new(RefCell::new(bytes)),
            offset: 0,
            length,
            node: false,
        }
    }
    /// A Node `Buffer` of these bytes.
    pub fn node(bytes: Vec<u8>) -> BytesData {
        BytesData {
            node: true,
            ..BytesData::new(bytes)
        }
    }
    pub fn to_vec(&self) -> Vec<u8> {
        self.buffer.borrow()[self.offset..self.offset + self.length].to_vec()
    }
    pub fn get(&self, index: usize) -> Option<u8> {
        if index < self.length {
            Some(self.buffer.borrow()[self.offset + index])
        } else {
            None
        }
    }
    pub fn set(&self, index: usize, byte: u8) {
        if index < self.length {
            self.buffer.borrow_mut()[self.offset + index] = byte;
        }
    }
}

/// Map/Set storage with live iteration: deleted entries leave tombstones so cursors keep their position.
#[derive(Default)]
pub struct MapData {
    pub entries: Vec<Option<(Value, Value)>>,
    pub index: std::collections::HashMap<crate::value::MapKey, usize>,
    pub live: usize,
}

impl MapData {
    pub fn get(&self, key: &Value) -> Option<&Value> {
        let k = crate::value::MapKey::of(key);
        self.index
            .get(&k)
            .and_then(|&i| self.entries[i].as_ref().map(|(_, v)| v))
    }
    pub fn has(&self, key: &Value) -> bool {
        self.index.contains_key(&crate::value::MapKey::of(key))
    }
    pub fn set(&mut self, key: Value, value: Value) {
        let k = crate::value::MapKey::of(&key);
        if let Some(&i) = self.index.get(&k) {
            if let Some(entry) = self.entries[i].as_mut() {
                entry.1 = value;
            }
            return;
        }
        // Map keys normalize -0 to +0.
        let key = if let Value::Number(n) = key
            && n == 0.0
        {
            Value::Number(0.0)
        } else {
            key
        };
        self.index.insert(k, self.entries.len());
        self.entries.push(Some((key, value)));
        self.live += 1;
    }
    pub fn delete(&mut self, key: &Value) -> bool {
        let k = crate::value::MapKey::of(key);
        match self.index.remove(&k) {
            Some(i) => {
                self.entries[i] = None;
                self.live -= 1;
                true
            }
            None => false,
        }
    }
    pub fn clear(&mut self) {
        for e in self.entries.iter_mut() {
            *e = None;
        }
        self.index.clear();
        self.live = 0;
    }
    pub fn size(&self) -> usize {
        self.live
    }
    /// Live entries in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = &(Value, Value)> {
        self.entries.iter().flatten()
    }
}

/// Weak collections: keys are program objects, held weakly.
#[derive(Default)]
pub struct WeakData {
    pub entries: std::collections::HashMap<usize, (Weak<ObjData>, Value)>,
}

impl WeakData {
    fn live(&self, key: &Obj) -> Option<&Value> {
        self.entries
            .get(&key.addr())
            .and_then(|(w, v)| if w.upgrade().is_some() { Some(v) } else { None })
    }
    pub fn get(&self, key: &Obj) -> Option<Value> {
        self.live(key).cloned()
    }
    pub fn has(&self, key: &Obj) -> bool {
        self.live(key).is_some()
    }
    pub fn set(&mut self, key: &Obj, value: Value) {
        self.entries.retain(|_, (w, _)| w.strong_count() > 0);
        self.entries
            .insert(key.addr(), (Rc::downgrade(&key.0), value));
    }
    pub fn delete(&mut self, key: &Obj) -> bool {
        let had = self.has(key);
        self.entries.remove(&key.addr());
        had
    }
}

/// Built-in kinds of objects. Each answers how it prints, coerces, iterates, and crosses to the host.
pub enum ObjKind {
    Ordinary,
    Array(RefCell<ArrayData>),
    /// An object with the [[ErrorData]] slot; `host` is the interpreter failure it materialized from.
    Error(RefCell<Option<Rc<PendingThrow>>>),
    Function(crate::interp::function::FuncKind),
    Arguments,
    Promise(Rc<crate::interp::runner::PromiseState>),
    Generator(Rc<crate::interp::generators::GeneratorHandle>),
    Iterator(Rc<dyn crate::interp::iteration::Cursor>),
    Date(Cell<f64>),
    RegExp(crate::stdlib::regexp::RegExpData),
    Map(RefCell<MapData>),
    Set(RefCell<MapData>),
    WeakMap(RefCell<WeakData>),
    WeakSet(RefCell<WeakData>),
    URLSearchParams(Rc<crate::stdlib::url::SearchParams>),
    Headers(RefCell<crate::stdlib::headers::HeadersData>),
    URL(crate::stdlib::url::UrlData),
    Bytes(BytesData),
}

pub struct ObjData {
    pub proto: RefCell<Option<Obj>>,
    pub props: RefCell<IndexMap<PropKey, Slot>>,
    /// [[Extensible]]: cleared by `Object.preventExtensions`, `seal`, and `freeze`.
    pub extensible: Cell<bool>,
    pub kind: ObjKind,
}

/// A reference to a program object (identity = pointer).
#[derive(Clone)]
pub struct Obj(pub Rc<ObjData>);

thread_local! {
    /// Every object allocated on this interpreter thread, so teardown can break reference cycles.
    static REGISTRY: RefCell<Registry> = RefCell::new(Registry::default());
}

#[derive(Default)]
struct Registry {
    objects: Vec<Weak<ObjData>>,
    compact_at: usize,
}

/// Clears every object allocated on this thread (properties, prototypes, element storage), breaking cycles so the
/// memory is released when the execution ends.
pub fn teardown_registry() {
    let objects = REGISTRY.with(|r| std::mem::take(&mut r.borrow_mut().objects));
    for weak in objects {
        if let Some(obj) = weak.upgrade() {
            let props = std::mem::take(&mut *obj.props.borrow_mut());
            let proto = obj.proto.borrow_mut().take();
            let kind_parts = clear_kind(&obj.kind);
            drop(props);
            drop(proto);
            drop(kind_parts);
        }
    }
}

fn clear_kind(kind: &ObjKind) -> Box<dyn std::any::Any> {
    match kind {
        ObjKind::Array(a) => Box::new(std::mem::take(&mut a.borrow_mut().items)),
        ObjKind::Map(m) | ObjKind::Set(m) => Box::new(std::mem::take(&mut *m.borrow_mut())),
        ObjKind::WeakMap(m) | ObjKind::WeakSet(m) => Box::new(std::mem::take(&mut *m.borrow_mut())),
        ObjKind::Error(h) => Box::new(h.borrow_mut().take()),
        ObjKind::Function(f) => Box::new(f.teardown()),
        ObjKind::Promise(cell) => Box::new(cell.teardown()),
        ObjKind::Generator(g) => Box::new(g.teardown()),
        ObjKind::Iterator(c) => Box::new(c.teardown()),
        ObjKind::URLSearchParams(p) => Box::new(p.teardown()),
        ObjKind::URL(u) => Box::new(u.teardown()),
        _ => Box::new(()),
    }
}

impl Obj {
    pub fn new(proto: Option<Obj>, kind: ObjKind) -> Obj {
        let obj = Obj(Rc::new(ObjData {
            proto: RefCell::new(proto),
            props: RefCell::new(IndexMap::new()),
            extensible: Cell::new(true),
            kind,
        }));
        REGISTRY.with(|r| {
            let mut r = r.borrow_mut();
            r.objects.push(Rc::downgrade(&obj.0));
            if r.objects.len() > r.compact_at.max(1024) {
                r.objects.retain(|w| w.strong_count() > 0);
                r.compact_at = r.objects.len() * 2;
            }
        });
        obj
    }
    pub fn ordinary(proto: &Obj) -> Obj {
        Obj::new(Some(proto.clone()), ObjKind::Ordinary)
    }
    pub fn array(proto: &Obj, items: Vec<Value>) -> Obj {
        Obj::array_holes(proto, items.into_iter().map(Some).collect())
    }
    pub fn array_holes(proto: &Obj, items: Vec<Option<Value>>) -> Obj {
        Obj::new(
            Some(proto.clone()),
            ObjKind::Array(RefCell::new(ArrayData {
                items,
                elements: DATA,
            })),
        )
    }
    pub fn ptr_eq(a: &Obj, b: &Obj) -> bool {
        Rc::ptr_eq(&a.0, &b.0)
    }
    pub fn addr(&self) -> usize {
        Rc::as_ptr(&self.0) as *const u8 as usize
    }
    pub fn kind(&self) -> &ObjKind {
        &self.0.kind
    }
    pub fn proto(&self) -> Option<Obj> {
        self.0.proto.borrow().clone()
    }
    pub fn set_proto(&self, proto: Option<Obj>) {
        *self.0.proto.borrow_mut() = proto;
    }
    pub fn extensible(&self) -> bool {
        self.0.extensible.get()
    }

    /// The class name `Object.prototype.toString` reports: `[object Map]`.
    pub fn tag(&self) -> &'static str {
        match &self.0.kind {
            ObjKind::Ordinary => "Object",
            ObjKind::Array(_) => "Array",
            ObjKind::Error(_) => "Error",
            ObjKind::Function(_) => "Function",
            ObjKind::Arguments => "Arguments",
            ObjKind::Promise(_) => "Promise",
            ObjKind::Generator(_) => "Generator",
            ObjKind::Iterator(_) => "Iterator",
            ObjKind::Date(_) => "Date",
            ObjKind::RegExp(_) => "RegExp",
            ObjKind::Map(_) => "Map",
            ObjKind::Set(_) => "Set",
            ObjKind::WeakMap(_) => "WeakMap",
            ObjKind::WeakSet(_) => "WeakSet",
            ObjKind::URLSearchParams(_) => "URLSearchParams",
            ObjKind::Headers(_) => "Headers",
            ObjKind::URL(_) => "URL",
            ObjKind::Bytes(_) => "Uint8Array",
        }
    }

    /// How diagnostics refer to a value of this kind.
    pub fn describe(&self) -> String {
        match &self.0.kind {
            ObjKind::Array(_) => "an array".into(),
            ObjKind::Function(_) => "a function".into(),
            ObjKind::Promise(_) => "an un-awaited Promise".into(),
            ObjKind::Generator(_) => "a generator".into(),
            ObjKind::Iterator(_) => "an iterator".into(),
            _ => {
                let tag = self.tag();
                if tag == "Object" {
                    return "a data object".into();
                }
                let article = if tag.starts_with(['A', 'E', 'I', 'O']) {
                    "an"
                } else {
                    "a"
                };
                format!("{article} {tag}")
            }
        }
    }

    pub fn is_array(&self) -> bool {
        matches!(self.0.kind, ObjKind::Array(_))
    }
    pub fn is_callable(&self) -> bool {
        matches!(self.0.kind, ObjKind::Function(_))
    }
    pub fn is_error(&self) -> bool {
        matches!(self.0.kind, ObjKind::Error(_))
    }
    pub fn is_promise(&self) -> bool {
        matches!(self.0.kind, ObjKind::Promise(_))
    }
    /// Interpreter machinery a program can hold but never inspect, serialize, or hand to the host.
    pub fn is_opaque(&self) -> bool {
        matches!(
            self.0.kind,
            ObjKind::Function(_)
                | ObjKind::Promise(_)
                | ObjKind::Generator(_)
                | ObjKind::Iterator(_)
        )
    }
    /// A built-in object around a host value (Date, Map, URL, ...).
    pub fn is_wrapper(&self) -> bool {
        matches!(
            self.0.kind,
            ObjKind::Date(_)
                | ObjKind::RegExp(_)
                | ObjKind::Map(_)
                | ObjKind::Set(_)
                | ObjKind::WeakMap(_)
                | ObjKind::WeakSet(_)
                | ObjKind::URLSearchParams(_)
                | ObjKind::Headers(_)
                | ObjKind::URL(_)
                | ObjKind::Bytes(_)
        )
    }
    pub fn array_data(&self) -> Option<&RefCell<ArrayData>> {
        match &self.0.kind {
            ObjKind::Array(a) => Some(a),
            _ => None,
        }
    }
    /// Snapshot of an array's elements, holes as `undefined`.
    pub fn array_values(&self) -> Vec<Value> {
        match &self.0.kind {
            ObjKind::Array(a) => a
                .borrow()
                .items
                .iter()
                .map(|v| v.clone().unwrap_or_default())
                .collect(),
            _ => Vec::new(),
        }
    }
    pub fn array_len(&self) -> usize {
        match &self.0.kind {
            ObjKind::Array(a) => a.borrow().items.len(),
            _ => 0,
        }
    }
    pub fn bytes(&self) -> Option<&BytesData> {
        match &self.0.kind {
            ObjKind::Bytes(b) => Some(b),
            _ => None,
        }
    }
    pub fn date_time(&self) -> Option<f64> {
        match &self.0.kind {
            ObjKind::Date(t) => Some(t.get()),
            _ => None,
        }
    }
}
