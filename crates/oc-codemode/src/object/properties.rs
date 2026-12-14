//! Property operations on objects: array-index keys, own lookup, prototype-chain reads, writes (including typed
//! elements), definitions, accessors, removal, and key enumeration.

use std::cell::RefCell;
use std::rc::Rc;

use super::{Attributes, DATA, Getter, LazyData, Obj, ObjKind, Setter, Slot};
use crate::interp::errors::{JsResult, type_error};
use crate::interp::limits::check_array_length;
use crate::value::{JsStr, PropKey, Sym, Value};

const MAX_ARRAY_INDEX: f64 = 4_294_967_295.0;

/// Canonical array index (`"0"`, `"12"`; not `"01"`), below 2^32 - 1.
pub fn parse_array_index(key: &JsStr) -> Option<usize> {
    let units = key.units();
    if units.is_empty() || units.len() > 10 {
        return None;
    }
    if units[0] == b'0' as u16 {
        return if units.len() == 1 { Some(0) } else { None };
    }
    let mut n: f64 = 0.0;
    for &u in units {
        if !(b'0' as u16..=b'9' as u16).contains(&u) {
            return None;
        }
        n = n * 10.0 + (u - b'0' as u16) as f64;
    }
    if n < MAX_ARRAY_INDEX {
        Some(n as usize)
    } else {
        None
    }
}

pub fn parse_array_index_key(key: &PropKey) -> Option<usize> {
    match key {
        PropKey::Str(s) => parse_array_index(s),
        PropKey::Sym(_) => None,
    }
}

fn is_indexed(target: &Obj) -> bool {
    matches!(target.0.kind, ObjKind::Array(_) | ObjKind::Bytes(_))
}

fn is_length(key: &PropKey) -> bool {
    matches!(key, PropKey::Str(s) if s.eq_str("length"))
}

/// The own property under `key`, including an array's live indexes and `length`.
pub fn own(target: &Obj, key: &PropKey) -> Option<Slot> {
    match &target.0.kind {
        ObjKind::Array(a) => {
            if let Some(at) = parse_array_index_key(key) {
                let data = a.borrow();
                return match data.items.get(at) {
                    Some(Some(v)) => Some(Slot::Data {
                        value: v.clone(),
                        attrs: data.elements,
                    }),
                    _ => None,
                };
            }
            if is_length(key) {
                let data = a.borrow();
                return Some(Slot::Data {
                    value: Value::Number(data.items.len() as f64),
                    attrs: Attributes {
                        writable: data.elements.writable,
                        enumerable: false,
                        configurable: false,
                    },
                });
            }
        }
        ObjKind::Bytes(b) => {
            if let Some(at) = parse_array_index_key(key) {
                return b.get(at).map(|byte| Slot::Data {
                    value: Value::Number(byte as f64),
                    attrs: DATA,
                });
            }
        }
        _ => {}
    }
    target.0.props.borrow().get(key).cloned()
}

fn read(slot: Slot, receiver: &Value) -> JsResult<Value> {
    match slot {
        Slot::Data { value, .. } => Ok(value),
        Slot::LazyData { value, .. } => Ok(value.borrow_mut().read()),
        Slot::Accessor { get, .. } => match get {
            Some(g) => g(receiver),
            None => Ok(Value::Undefined),
        },
        Slot::JsAccessor { .. } => Ok(Value::Undefined),
    }
}

pub fn has_own(target: &Obj, key: &PropKey) -> bool {
    own(target, key).is_some()
}

pub fn get_own(target: &Obj, key: &PropKey) -> JsResult<Value> {
    match own(target, key) {
        Some(slot) => read(slot, &Value::Object(target.clone())),
        None => Ok(Value::Undefined),
    }
}

/// [[Get]]: walks the prototype chain; accessors see `receiver`, which is the primitive for wrapper prototypes.
pub fn get_with_receiver(target: &Obj, key: &PropKey, receiver: &Value) -> JsResult<Value> {
    let mut current = Some(target.clone());
    while let Some(obj) = current {
        if let Some(slot) = own(&obj, key) {
            return read(slot, receiver);
        }
        current = obj.proto();
    }
    Ok(Value::Undefined)
}

pub fn get(target: &Obj, key: &PropKey) -> JsResult<Value> {
    get_with_receiver(target, key, &Value::Object(target.clone()))
}

/// Convenience: `get` by a Rust string key.
pub fn get_str(target: &Obj, key: &str) -> JsResult<Value> {
    get(target, &PropKey::str(key))
}

pub fn has(target: &Obj, key: &PropKey) -> bool {
    let mut current = Some(target.clone());
    while let Some(obj) = current {
        if own(&obj, key).is_some() {
            return true;
        }
        current = obj.proto();
    }
    false
}

/// Whether `proto` is on `value`'s prototype chain (OrdinaryHasInstance).
pub fn has_prototype(value: &Value, proto: &Obj) -> bool {
    let mut current = match value {
        Value::Object(o) => o.proto(),
        _ => None,
    };
    while let Some(obj) = current {
        if Obj::ptr_eq(&obj, proto) {
            return true;
        }
        current = obj.proto();
    }
    false
}

/// Creating a property on a non-extensible object is the one [[Set]] failure with its own message.
pub fn reject_addition(target: &Obj, key: &str) -> JsResult<()> {
    if target.extensible() {
        return Ok(());
    }
    Err(type_error(format!(
        "Cannot add property {key}, object is not extensible."
    )))
}

/// ToNumber for writes into a Uint8Array and array `length` (no program-defined methods).
fn number_for_write(value: &Value) -> f64 {
    crate::interp::coerce::coerce_to_number(value)
}

/// ToUint8 (modulo 256), as typed array element writes do.
pub fn to_uint8(n: f64) -> u8 {
    if !n.is_finite() {
        return 0;
    }
    let t = n.trunc();
    let m = t.rem_euclid(256.0);
    m as u8
}

/// Writes an element or `length`; `None` when `key` is neither.
fn write_element(target: &Obj, key: &PropKey, value: &Value) -> JsResult<Option<bool>> {
    match &target.0.kind {
        ObjKind::Bytes(b) => {
            if let Some(at) = parse_array_index_key(key) {
                b.set(at, to_uint8(number_for_write(value)));
                return Ok(Some(true));
            }
            Ok(None)
        }
        ObjKind::Array(a) => {
            if let Some(at) = parse_array_index_key(key) {
                let exists = matches!(a.borrow().items.get(at), Some(Some(_)));
                if !exists {
                    reject_addition(target, &at.to_string())?;
                    if at >= crate::interp::limits::MAX_ARRAY_LENGTH {
                        return Err(crate::interp::errors::range_error("Invalid array length"));
                    }
                }
                let mut data = a.borrow_mut();
                if at >= data.items.len() {
                    data.items.resize(at + 1, None);
                }
                data.items[at] = Some(value.clone());
                return Ok(Some(true));
            }
            if !is_length(key) {
                return Ok(None);
            }
            let length = match value {
                Value::Number(n) => *n,
                other => number_for_write(other),
            };
            if !(length.fract() == 0.0 && length.is_finite()) || length < 0.0 {
                return Err(crate::interp::errors::range_error("Invalid array length"));
            }
            let length = length as usize;
            {
                let data = a.borrow();
                // Shrinking deletes elements, which a sealed array forbids.
                if length < data.items.len() && !data.elements.configurable {
                    return Ok(Some(false));
                }
            }
            check_array_length(length as f64)?;
            a.borrow_mut().items.resize(length, None);
            Ok(Some(true))
        }
        _ => Ok(None),
    }
}

/// [[Set]]: an inherited setter or read-only property decides before an own data property is created.
pub fn set(target: &Obj, key: &PropKey, value: Value) -> JsResult<bool> {
    let mut current = Some(target.clone());
    while let Some(obj) = current {
        let slot = own(&obj, key);
        let Some(slot) = slot else {
            current = obj.proto();
            continue;
        };
        match slot {
            Slot::Accessor { set: setter, .. } => {
                return match setter {
                    None => Ok(false),
                    Some(s) => {
                        s(&Value::Object(target.clone()), value)?;
                        Ok(true)
                    }
                };
            }
            Slot::JsAccessor { .. } => return Ok(false),
            Slot::Data { attrs, .. } => {
                if !attrs.writable {
                    return Ok(false);
                }
                if !Obj::ptr_eq(&obj, target) {
                    break;
                }
                if is_indexed(target)
                    && let Some(written) = write_element(target, key, &value)?
                {
                    return Ok(written);
                }
                if let Some(Slot::Data { value: v, .. }) = target.0.props.borrow_mut().get_mut(key)
                {
                    *v = value;
                }
                return Ok(true);
            }
            Slot::LazyData { attrs, value: data } => {
                if !attrs.writable {
                    return Ok(false);
                }
                if !Obj::ptr_eq(&obj, target) {
                    break;
                }
                data.borrow_mut().write(value);
                return Ok(true);
            }
        }
    }
    if is_indexed(target)
        && let Some(written) = write_element(target, key, &value)?
    {
        return Ok(written);
    }
    reject_addition(target, &key.display())?;
    target
        .0
        .props
        .borrow_mut()
        .insert(key.clone(), Slot::Data { value, attrs: DATA });
    Ok(true)
}

/// [[DefineOwnProperty]] for a data property, ignoring the chain.
pub fn define(target: &Obj, key: impl Into<PropKey>, value: Value, attrs: Attributes) {
    let key = key.into();
    if is_indexed(target) {
        if let Ok(Some(_)) = write_element(target, &key, &value) {
            return;
        }
        if parse_array_index_key(&key).is_some() || (target.is_array() && is_length(&key)) {
            return;
        }
    }
    target
        .0
        .props
        .borrow_mut()
        .insert(key, Slot::Data { value, attrs });
}

/// `define` with ordinary data attributes.
pub fn define_data(target: &Obj, key: impl Into<PropKey>, value: Value) {
    define(target, key, value, DATA);
}

pub fn define_lazy_data(
    target: &Obj,
    key: impl Into<PropKey>,
    error: Obj,
    trace: String,
    attrs: Attributes,
) {
    target.0.props.borrow_mut().insert(
        key.into(),
        Slot::LazyData {
            value: Rc::new(RefCell::new(LazyData {
                error,
                trace,
                value: None,
            })),
            attrs,
        },
    );
}

pub fn define_accessor(
    target: &Obj,
    key: impl Into<PropKey>,
    get: Option<Getter>,
    set: Option<Setter>,
) {
    target.0.props.borrow_mut().insert(
        key.into(),
        Slot::Accessor {
            get,
            set,
            enumerable: false,
            configurable: true,
        },
    );
}

/// Defines or updates an interpreted accessor while retaining the other half of an existing getter/setter pair.
pub fn define_js_accessor(
    target: &Obj,
    key: impl Into<PropKey>,
    get: Option<Value>,
    set: Option<Value>,
) {
    define_js_accessor_with_enumerability(target, key, get, set, false);
}

/// Defines an interpreted accessor, preserving the JS object-literal enumerable default.
pub fn define_js_accessor_enumerable(
    target: &Obj,
    key: impl Into<PropKey>,
    get: Option<Value>,
    set: Option<Value>,
) {
    define_js_accessor_with_enumerability(target, key, get, set, true);
}

fn define_js_accessor_with_enumerability(
    target: &Obj,
    key: impl Into<PropKey>,
    get: Option<Value>,
    set: Option<Value>,
    enumerable: bool,
) {
    let key = key.into();
    let (old_get, old_set, old_enumerable) = match target.0.props.borrow().get(&key) {
        Some(Slot::JsAccessor {
            get,
            set,
            enumerable,
            ..
        }) => (get.clone(), set.clone(), *enumerable),
        _ => (None, None, enumerable),
    };
    target.0.props.borrow_mut().insert(
        key,
        Slot::JsAccessor {
            get: get.or(old_get),
            set: set.or(old_set),
            enumerable: old_enumerable,
            configurable: true,
        },
    );
}

/// Finds an interpreted accessor on the target or its prototype chain. A nearer data/native property shadows it.
pub fn js_accessor(target: &Obj, key: &PropKey) -> Option<(Option<Value>, Option<Value>)> {
    let mut current = Some(target.clone());
    while let Some(obj) = current {
        match own(&obj, key) {
            Some(Slot::JsAccessor { get, set, .. }) => return Some((get, set)),
            Some(_) => return None,
            None => current = obj.proto(),
        }
    }
    None
}

/// [[Delete]]; false when the property is non-configurable.
pub fn remove(target: &Obj, key: &PropKey) -> bool {
    match &target.0.kind {
        ObjKind::Bytes(b) => {
            if let Some(at) = parse_array_index_key(key) {
                return at >= b.length;
            }
        }
        ObjKind::Array(a) => {
            if let Some(at) = parse_array_index_key(key) {
                let mut data = a.borrow_mut();
                let exists = matches!(data.items.get(at), Some(Some(_)));
                if exists && !data.elements.configurable {
                    return false;
                }
                if exists {
                    data.items[at] = None;
                }
                return true;
            }
            if is_length(key) {
                return false;
            }
        }
        _ => {}
    }
    let mut props = target.0.props.borrow_mut();
    match props.get(key) {
        None => true,
        Some(slot) if !slot.configurable() => false,
        Some(_) => {
            props.shift_remove(key);
            true
        }
    }
}

/// JS order: array indexes, integer-like keys ascending, other strings, then symbols.
pub fn own_keys(target: &Obj) -> Vec<PropKey> {
    let mut out: Vec<PropKey> = Vec::new();
    match &target.0.kind {
        ObjKind::Array(a) => {
            let data = a.borrow();
            for (i, item) in data.items.iter().enumerate() {
                if item.is_some() {
                    out.push(PropKey::Str(index_key(i)));
                }
            }
            out.push(PropKey::str("length"));
        }
        ObjKind::Bytes(b) => {
            for i in 0..b.length {
                out.push(PropKey::Str(index_key(i)));
            }
        }
        _ => {}
    }
    let props = target.0.props.borrow();
    let mut integers: Vec<(usize, PropKey)> = Vec::new();
    let mut strings: Vec<PropKey> = Vec::new();
    let mut symbols: Vec<PropKey> = Vec::new();
    for key in props.keys() {
        match key {
            PropKey::Str(s) => match parse_array_index(s) {
                Some(i) => integers.push((i, key.clone())),
                None => strings.push(key.clone()),
            },
            PropKey::Sym(_) => symbols.push(key.clone()),
        }
    }
    integers.sort_by_key(|(i, _)| *i);
    out.extend(integers.into_iter().map(|(_, k)| k));
    out.extend(strings);
    out.extend(symbols);
    out
}

pub fn index_key(i: usize) -> JsStr {
    JsStr::from(i.to_string())
}

fn enumerable(target: &Obj, key: &PropKey) -> bool {
    own(target, key).map(|s| s.enumerable()).unwrap_or(false)
}

/// Own enumerable keys, including the iterator symbols; what spread and `Object.assign` copy.
pub fn enumerable_keys(target: &Obj) -> Vec<PropKey> {
    own_keys(target)
        .into_iter()
        .filter(|k| enumerable(target, k))
        .collect()
}

/// Own enumerable string keys: `Object.keys`.
pub fn keys(target: &Obj) -> Vec<JsStr> {
    own_keys(target)
        .into_iter()
        .filter_map(|k| match k {
            PropKey::Str(s) if enumerable(target, &PropKey::Str(s.clone())) => Some(s),
            _ => None,
        })
        .collect()
}

/// Own enumerable string entries: `Object.entries` and serialization.
pub fn entries(target: &Obj) -> JsResult<Vec<(JsStr, Value)>> {
    let mut out = Vec::new();
    for key in keys(target) {
        let value = get_own(target, &PropKey::Str(key.clone()))?;
        out.push((key, value));
    }
    Ok(out)
}

pub fn record(proto: &Obj, fields: Vec<(&str, Value)>) -> Obj {
    let target = Obj::ordinary(proto);
    for (key, value) in fields {
        define_data(&target, key, value);
    }
    target
}

/// Copies own enumerable properties with [[Set]], skipping `skip`.
pub fn assign(target: &Obj, source: &Obj, skip: Option<&[PropKey]>) -> JsResult<()> {
    for key in enumerable_keys(source) {
        if let Some(skip) = skip
            && skip.contains(&key)
        {
            continue;
        }
        let value = get_own(source, &key)?;
        set(target, &key, value)?;
    }
    Ok(())
}

/// The iterator symbols as property keys.
pub fn sym_key(sym: Sym) -> PropKey {
    PropKey::Sym(sym)
}
