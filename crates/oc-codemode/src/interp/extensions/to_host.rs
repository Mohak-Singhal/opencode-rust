//! JS-to-host value conversion across the extension boundary (split from
//! `extensions` for size): argument crossing and error/array/object copies.

use std::collections::HashSet;

use super::super::coerce::coerce_to_string;
use super::super::errors::{JsResult, Thrown, type_error};
use super::super::limits::MAX_VALUE_DEPTH;
use super::super::{Rt, describe_value};
use super::UNCROSSED;
use crate::host::HostValue;
use crate::object::{Obj, ObjKind, get, has, keys};
use crate::value::{PropKey, Value};

/// How the arguments of one host call crossed: as host copies, or not yet, because promises in them have not
/// fulfilled; the call is made again once they settle (upstream `HostCalls.call` and `$vmHostWait`).
pub enum Crossed {
    Ready(Vec<HostValue>),
    Waiting(Vec<Obj>),
}

/// A host call's arguments as host copies, each labelled `Argument <n> to <label>` in diagnostics (2.3.1,
/// `hostGlobals`' `toHost` under core's translation, #64487/#64513): a function anywhere is left out, as
/// `JSON.stringify` leaves it out (an object's key is skipped, an array's item is `null`, a Map's or Set's entry is
/// `undefined`, and an argument is `undefined`), and a promise is replaced by its value once fulfilled. A program's
/// `toJSON` is never run. With `back` (an extension function's call, which takes functions, #64472), a function that
/// was inside a host result crosses back as its own host function instead.
pub fn cross_arguments(values: &[Value], label: &str, back: bool) -> JsResult<Crossed> {
    let mut waiting = Vec::new();
    let mut args = Vec::with_capacity(values.len());
    let rt = if back {
        super::super::current_rt()
    } else {
        None
    };
    for (i, v) in values.iter().enumerate() {
        let copied = to_host_with(
            v,
            &format!("Argument {} to {label}", i + 1),
            0,
            &mut HashSet::new(),
            &mut waiting,
            rt.as_ref(),
        )?;
        args.push(copied.unwrap_or(HostValue::Undefined));
    }
    Ok(if waiting.is_empty() {
        Crossed::Ready(args)
    } else {
        Crossed::Waiting(waiting)
    })
}

/// A program value as a host copy; `None` when it is left out (a function). A promise that has not fulfilled goes to
/// `waiting` (its place holds `undefined` until the copy is made again).
pub fn to_host(
    value: &Value,
    label: &str,
    depth: usize,
    seen: &mut HashSet<usize>,
    waiting: &mut Vec<Obj>,
) -> JsResult<Option<HostValue>> {
    to_host_with(value, label, depth, seen, waiting, None)
}

// As `to_host`; with `back`, the run whose functions from host results cross back as themselves.
fn to_host_with(
    value: &Value,
    label: &str,
    depth: usize,
    seen: &mut HashSet<usize>,
    waiting: &mut Vec<Obj>,
    back: Option<&Rt>,
) -> JsResult<Option<HostValue>> {
    if depth > MAX_VALUE_DEPTH {
        return Err(type_error(format!(
            "{label} exceeds the maximum value depth of {MAX_VALUE_DEPTH}."
        )));
    }
    if let (Some(rt), Value::Object(o)) = (back, value)
        && let Some((_, f)) = rt.hosted.borrow().get(&o.addr())
    {
        return Ok(Some(HostValue::Function(f.clone())));
    }
    let o = match value {
        Value::Undefined => return Ok(Some(HostValue::Undefined)),
        Value::Null => return Ok(Some(HostValue::Null)),
        Value::Bool(b) => return Ok(Some(HostValue::Bool(*b))),
        Value::Number(n) => return Ok(Some(HostValue::Number(*n))),
        Value::BigInt(_) => {
            return Err(type_error(format!(
                "{label} contains a bigint, which cannot be passed to the host."
            )));
        }
        Value::String(s) => return Ok(Some(HostValue::String(s.to_rust()))),
        // `typeof` "function": program and host functions, and paths into `tools`.
        Value::Object(o) if o.is_callable() => return Ok(None),
        Value::Tool(t) if !t.path().is_empty() => return Ok(None),
        Value::Object(o) if seen.contains(&o.addr()) => {
            return Err(type_error(format!("{label} contains a circular value.")));
        }
        Value::Object(o) if o.is_promise() => {
            let Some(result) = super::super::runner::fulfilled_value(o) else {
                waiting.push(o.clone());
                return Ok(Some(HostValue::Undefined));
            };
            seen.insert(o.addr());
            let copied = to_host_with(&result, label, depth + 1, seen, waiting, back);
            seen.remove(&o.addr());
            return copied;
        }
        Value::Object(o) if !o.is_opaque() => o.clone(),
        other => {
            return Err(type_error(format!(
                "{label} contains {}, which cannot be passed to the host.",
                describe_value(other)
            )));
        }
    };
    seen.insert(o.addr());
    let result = (|| -> JsResult<HostValue> {
        let mut next = |item: &Value| to_host_with(item, label, depth + 1, seen, waiting, back);
        Ok(match o.kind() {
            ObjKind::Error(_) => error_to_host(&o, &mut next)?,
            ObjKind::Array(_) => array_to_host(&o, &mut next)?,
            ObjKind::Date(t) => HostValue::Date(t.get()),
            ObjKind::RegExp(r) => HostValue::RegExp {
                source: r.source(),
                flags: r.flags.clone(),
            },
            ObjKind::URL(u) => HostValue::Url(u.href()),
            ObjKind::URLSearchParams(p) => HostValue::SearchParams(p.pairs()),
            ObjKind::Headers(h) => HostValue::Headers(h.borrow().list()),
            ObjKind::Bytes(b) if b.node => HostValue::Buffer(b.to_vec()),
            ObjKind::Bytes(b) => HostValue::Bytes(b.to_vec()),
            ObjKind::Map(m) => {
                let entries: Vec<(Value, Value)> = m.borrow().iter().cloned().collect();
                let mut out = Vec::with_capacity(entries.len());
                for (k, v) in &entries {
                    let k = next(k)?.unwrap_or(HostValue::Undefined);
                    out.push((k, next(v)?.unwrap_or(HostValue::Undefined)));
                }
                HostValue::Map(out)
            }
            ObjKind::Set(s) => {
                let items: Vec<Value> = s.borrow().iter().map(|(k, _)| k.clone()).collect();
                HostValue::Set(
                    items
                        .iter()
                        .map(|v| Ok(next(v)?.unwrap_or(HostValue::Undefined)))
                        .collect::<JsResult<_>>()?,
                )
            }
            _ => object_to_host(&o, &mut next)?,
        })
    })();
    seen.remove(&o.addr());
    result.map(Some)
}

fn error_to_host(
    o: &Obj,
    next: &mut dyn FnMut(&Value) -> JsResult<Option<HostValue>>,
) -> JsResult<HostValue> {
    Ok({
        let name = coerce_to_string(&get(o, &PropKey::str("name"))?).to_rust();
        let message = match get(o, &PropKey::str("message"))? {
            Value::Undefined => String::new(),
            m => coerce_to_string(&m).to_rust(),
        };
        let mut cause = None;
        let mut fields = Vec::new();
        let mut names: Vec<String> = vec!["cause".into()];
        for k in keys(o) {
            let k = k.to_rust();
            if !names.contains(&k) {
                names.push(k);
            }
        }
        for key in names {
            if UNCROSSED.contains(&key.as_str()) || key == "message" || !has(o, &PropKey::str(&key))
            {
                continue;
            }
            let item = match next(&get(o, &PropKey::str(&key))?) {
                Ok(Some(v)) => v,
                Ok(None) | Err(Thrown::Pending(_)) => continue,
                Err(e) => return Err(e),
            };
            if key == "cause" {
                cause = Some(Box::new(item));
            } else {
                fields.push((key, item));
            }
        }
        HostValue::Error {
            name,
            message,
            cause,
            fields,
        }
    })
}

fn array_to_host(
    o: &Obj,
    next: &mut dyn FnMut(&Value) -> JsResult<Option<HostValue>>,
) -> JsResult<HostValue> {
    Ok({
        let elements = o.array_data().expect("array").borrow().items.clone();
        if elements.iter().any(Option::is_none) {
            let length = elements.len();
            let mut entries = Vec::new();
            for (index, item) in elements.iter().enumerate() {
                if let Some(item) = item {
                    entries.push((index, next(item)?.unwrap_or(HostValue::Null)));
                }
            }
            HostValue::SparseArray { length, entries }
        } else {
            HostValue::Array(
                elements
                    .iter()
                    .map(|v| {
                        Ok(next(v.as_ref().expect("checked dense"))?.unwrap_or(HostValue::Null))
                    })
                    .collect::<JsResult<_>>()?,
            )
        }
    })
}

fn object_to_host(
    o: &Obj,
    next: &mut dyn FnMut(&Value) -> JsResult<Option<HostValue>>,
) -> JsResult<HostValue> {
    Ok({
        let mut fields = Vec::new();
        for key in keys(o) {
            if key.eq_str("__proto__") {
                continue;
            }
            let item = get(o, &PropKey::Str(key.clone()))?;
            if let Some(item) = next(&item)? {
                fields.push((key.to_rust(), item));
            }
        }
        HostValue::Object(fields)
    })
}
