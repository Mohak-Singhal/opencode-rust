//! `Array` and `Array.prototype`. Port of `stdlib/array.ts`.
//!
//! Two helpers are shared with the `Uint8Array` port (`stdlib/bytes.rs`), as upstream exports them:
//!
//! - [`sort_array`]`(rt, values, &comparator, "Uint8Array.sort", site).await` sorts a snapshot like
//!   `Array.prototype.sort`: without a comparator by the built-in string form (UTF-16 code-unit order), with one by a
//!   stable top-down merge sort that calls it as `comparator(a, b)` (a NaN result counts as equal); `undefined`
//!   values sort last and are never passed to the comparator. The comparator is validated with
//!   `apply_collection_callback` under `name`.
//! - [`callback_methods`]`("Uint8Array", Elements { receiver, length, get, wrap })` builds `map`, `filter`, `find`,
//!   `findIndex`, `findLast`, `findLastIndex`, `some`, `every`, `forEach`, `reduce`, and `reduceRight`. They fix the
//!   iteration length when called and read the elements live through the [`Elements`] accessors:
//!   - `receiver(&this, name)` narrows `this` (`name` is the bare method name, e.g. `"map"`) or returns the
//!     incompatible-receiver TypeError, e.g. `receiver(this, &format!("Uint8Array.prototype.{name}"), |o| ...)`;
//!   - `length(&obj)` is the current length; `get(&obj, index)` is the element, or `None` for a hole or an index
//!     past the end (the `index in target` test);
//!   - `wrap(rt, values)` builds what `map` and `filter` return; `None` entries are holes `map` skipped (never
//!     produced for a collection without holes).

use crate::interp::callback::{Callback, apply_collection_callback};
use crate::interp::coerce::coerce_to_integer;
use crate::interp::errors::{JsResult, invalid_data, range_error, type_error};
use crate::interp::function::{
    Method, NResult, NativeFn, arg, constructor, method, methods, prototype_from, receiver,
};
use crate::interp::iteration::{self, ArrayCursor, Mode, iterator_object, preserve_consumer_error};
use crate::interp::limits::{MAX_ARRAY_LENGTH, check_array_length};
use crate::interp::{Rt, Site, describe_value};
use crate::object::{HIDDEN, Obj, ObjKind, define, get, get_str, index_key, reject_addition};
use crate::value::{PropKey, Sym, Value};
use std::rc::Rc;

macro_rules! tri {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(e) => return NResult::err(e),
        }
    };
}

mod callbacks;
mod sorting;

pub use callbacks::{Elements, GetFn, LengthFn, ReceiverFn, WrapFn, callback_methods};
pub use sorting::sort_array;
mod methods;
use methods::{
    array_at, array_concat, array_copy_within, array_fill, array_flat_map, array_includes,
    array_index_of, array_join, array_last_index_of, array_push, array_slice, array_sort,
    array_splice, array_to_locale_string, array_to_spliced, array_to_string, array_unshift,
    array_with,
};

/// A snapshot of an array's elements (`None` is a hole).
fn items_of(o: &Obj) -> Vec<Option<Value>> {
    o.array_data()
        .map(|a| a.borrow().items.clone())
        .unwrap_or_default()
}

/// A snapshot with holes read as `undefined`, as spread and `[...items]` see it.
fn dense_of(o: &Obj) -> Vec<Value> {
    o.array_values()
}

fn with_items<T>(o: &Obj, f: impl FnOnce(&mut Vec<Option<Value>>) -> T) -> T {
    let data = o.array_data().expect("array receiver");
    f(&mut data.borrow_mut().items)
}

fn read_items<T>(o: &Obj, f: impl FnOnce(&Vec<Option<Value>>) -> T) -> T {
    let data = o.array_data().expect("array receiver");
    f(&data.borrow().items)
}

fn wrap(rt: &Rt, items: Vec<Option<Value>>) -> Value {
    Value::Object(Obj::array_holes(&rt.builtins.array, items))
}

fn wrap_dense(rt: &Rt, items: Vec<Value>) -> Value {
    Value::Object(Obj::array(&rt.builtins.array, items))
}

/// `optNumber`: ToIntegerOrInfinity, keeping `undefined` absent.
fn opt_number(value: &Value) -> JsResult<Option<f64>> {
    if value.is_undefined() {
        return Ok(None);
    }
    if matches!(value, Value::BigInt(_)) {
        return Err(type_error("Cannot convert a BigInt value to a number."));
    }
    Ok(Some(coerce_to_integer(value)))
}

/// A relative index clamped to `0..=len` (slice, fill, splice, copyWithin).
fn relative(n: f64, len: usize) -> usize {
    let length = len as f64;
    if n < 0.0 {
        (length + n).max(0.0) as usize
    } else {
        n.min(length) as usize
    }
}

fn this_array(this: &Value, name: &str) -> JsResult<Obj> {
    receiver(this, &format!("Array.prototype.{name}"), |o| o.is_array())
}

/// A mutating method fails where its first element write, delete, or `length` write would on a frozen, sealed, or
/// non-extensible array. `growth` is given by the methods that always write `length`, even when it is 0; holes a
/// method would fill on a non-extensible array are not checked.
fn mutable(target: &Obj, growth: Option<i64>) -> JsResult<()> {
    let (length, elements) = {
        let data = target.array_data().expect("array receiver").borrow();
        (data.items.len(), data.elements)
    };
    let g = growth.unwrap_or(0);
    if g > 0 {
        reject_addition(target, &length.to_string())?;
    }
    if g < 0 && length > 0 && !elements.configurable {
        return Err(type_error(format!(
            "Cannot delete property '{}'.",
            length - 1
        )));
    }
    if !elements.writable && (length > 0 || growth.is_some()) {
        let key = if length > 0 {
            "0".to_string()
        } else {
            "length".to_string()
        };
        return Err(type_error(format!(
            "Cannot assign to read only property '{key}'."
        )));
    }
    Ok(())
}

fn array_like_source(source: &Value) -> JsResult<(usize, Obj)> {
    // JS would treat a promise as an empty array-like; that would hide a missing `await`.
    if let Value::Object(o) = source
        && !o.is_promise()
    {
        let raw_length = get_str(o, "length")?;
        if matches!(raw_length, Value::BigInt(_)) {
            return Err(type_error("Cannot convert a BigInt value to a number."));
        }
        let length = coerce_to_integer(&raw_length).max(0.0);
        check_array_length(length)?;
        return Ok((length as usize, o.clone()));
    }
    Err(invalid_data(format!(
        "Array.from expects an iterable or array-like value, received {}.",
        describe_value(source)
    )))
}

async fn array_from(
    rt: Rt,
    args: Vec<Value>,
    apply: Option<Callback>,
    site: Site,
) -> JsResult<Value> {
    let source = arg(&args, 0);
    let this_arg = arg(&args, 2);
    let cursor = iteration::iterate(&rt, &source, None, site).await?;
    let Some(cursor) = cursor else {
        if let Value::Object(o) = &source
            && matches!(o.kind(), ObjKind::Generator(_))
        {
            return Err(type_error(format!(
                "Array.from expects a synchronous iterable or array-like value, received {}.",
                describe_value(&source)
            )));
        }
        let (length, from) = array_like_source(&source)?;
        let mut values = Vec::new();
        for index in 0..length {
            let item = get(&from, &PropKey::Str(index_key(index)))?;
            values.push(match &apply {
                None => item,
                Some(apply) => {
                    apply(
                        &rt,
                        vec![item, Value::Number(index as f64)],
                        this_arg.clone(),
                        site,
                    )
                    .await?
                }
            });
        }
        return Ok(wrap_dense(&rt, values));
    };
    let mut values = Vec::new();
    let mut index = 0usize;
    loop {
        let step = cursor.next().await?;
        if step.done {
            return Ok(wrap_dense(&rt, values));
        }
        values.push(match &apply {
            None => step.value,
            Some(apply) => {
                let mapped = apply(
                    &rt,
                    vec![step.value, Value::Number(index as f64)],
                    this_arg.clone(),
                    site,
                )
                .await;
                preserve_consumer_error(&cursor, mapped).await?
            }
        });
        index += 1;
    }
}

/// The JS `splice` on a plain list: relative start, clamped delete count.
fn splice_list(list: &mut Vec<Value>, start: f64, delete_count: Option<f64>, inserted: Vec<Value>) {
    let len = list.len();
    let from = relative(start, len);
    let count = match delete_count {
        None => len - from,
        Some(n) => n.max(0.0).min((len - from) as f64) as usize,
    };
    list.splice(from..from + count, inserted);
}

fn flatten(items: &[Option<Value>], depth: f64, out: &mut Vec<Value>) -> JsResult<()> {
    for item in items.iter().flatten() {
        match item {
            Value::Object(o) if o.is_array() && depth > 0.0 => {
                flatten(&items_of(o), depth - 1.0, out)?
            }
            _ => {
                out.push(item.clone());
                if out.len() > MAX_ARRAY_LENGTH {
                    check_array_length(out.len() as f64)?;
                }
            }
        }
    }
    Ok(())
}

// Array constructs identically with or without new, like JS.
fn construct_array(args: Vec<Value>, into: &Obj) -> JsResult<Value> {
    if args.len() != 1 {
        return Ok(Value::Object(Obj::array(into, args)));
    }
    let first = args.into_iter().next().unwrap_or_default();
    let Value::Number(n) = first else {
        return Ok(Value::Object(Obj::array(into, vec![first])));
    };
    if !n.is_finite() || n.trunc() != n || n < 0.0 || n > MAX_ARRAY_LENGTH as f64 {
        return Err(range_error("Invalid array length."));
    }
    // Sparse like JS: Array(3) has holes, and combinator loops already skip them.
    Ok(Value::Object(Obj::array_holes(
        into,
        vec![None; n as usize],
    )))
}

pub fn array_global(rt: &Rt) -> Value {
    let b = &rt.builtins;
    let proto = b.array.clone();
    let array = constructor(
        &b.function,
        &proto,
        "Array",
        1,
        NativeFn {
            call: Rc::new(|rt, _, _, args| {
                NResult::Ready(construct_array(args, &rt.builtins.array))
            }),
            construct: Some(Rc::new(|rt, _, args, new_target| {
                NResult::Ready(construct_array(
                    args,
                    &prototype_from(&new_target, &rt.builtins.array),
                ))
            })),
            callback: true,
        },
    );
    methods(
        &b.function,
        &array,
        vec![
            method("isArray", 1, |_, _, _, args| {
                NResult::ok(matches!(arg(&args, 0), Value::Object(o) if o.is_array()))
            }),
            method("of", 0, |rt, _, _, args| NResult::ok(wrap_dense(rt, args))),
            method("from", 1, |rt, site, _, args| {
                let mapper = arg(&args, 1);
                let apply = if args.len() < 2 || mapper.is_undefined() {
                    None
                } else {
                    Some(tri!(apply_collection_callback(&mapper, "Array.from")))
                };
                NResult::future(array_from(rt.clone(), args, apply, site))
            }),
        ],
    );

    let mut table: Vec<Method> = vec![
        method("join", 1, array_join),
        method("toString", 0, array_to_string),
        method("includes", 1, array_includes),
        method("indexOf", 1, array_index_of),
        method("lastIndexOf", 1, array_last_index_of),
        method("at", 1, array_at),
        method("slice", 2, array_slice),
        method("concat", 1, array_concat),
        method("flat", 0, |rt, _, this, args| {
            let target = tri!(this_array(&this, "flat"));
            let depth = tri!(opt_number(&arg(&args, 0))).unwrap_or(1.0);
            let mut out = Vec::new();
            tri!(flatten(&items_of(&target), depth, &mut out));
            tri!(check_array_length(out.len() as f64));
            NResult::ok(wrap_dense(rt, out))
        }),
        method("reverse", 0, |_, _, this, _| {
            let target = tri!(this_array(&this, "reverse"));
            // Fewer than two elements means no writes at all, so a frozen one-element array reverses fine.
            if target.array_len() > 1 {
                tri!(mutable(&target, None));
            }
            with_items(&target, |items| items.reverse());
            NResult::ok(Value::Object(target))
        }),
        method("sort", 1, array_sort),
        method("toSorted", 1, |rt, site, this, args| {
            let target = tri!(this_array(&this, "toSorted"));
            let values = dense_of(&target);
            let comparator = arg(&args, 0);
            let rt = rt.clone();
            NResult::future(async move {
                let sorted = sort_array(&rt, values, &comparator, "Array.toSorted", site).await?;
                Ok(wrap_dense(&rt, sorted))
            })
        }),
        method("toReversed", 0, |rt, _, this, _| {
            let target = tri!(this_array(&this, "toReversed"));
            let mut values = dense_of(&target);
            values.reverse();
            NResult::ok(wrap_dense(rt, values))
        }),
        method("with", 2, array_with),
        method("push", 1, array_push),
        method("unshift", 1, array_unshift),
        method("pop", 0, |_, _, this, _| {
            let target = tri!(this_array(&this, "pop"));
            tri!(mutable(&target, Some(-1)));
            NResult::ok(with_items(&target, |items| {
                items.pop().flatten().unwrap_or_default()
            }))
        }),
        method("shift", 0, |_, _, this, _| {
            let target = tri!(this_array(&this, "shift"));
            tri!(mutable(&target, Some(-1)));
            NResult::ok(with_items(&target, |items| {
                if items.is_empty() {
                    Value::Undefined
                } else {
                    items.remove(0).unwrap_or_default()
                }
            }))
        }),
        method("splice", 2, array_splice),
        method("toSpliced", 2, array_to_spliced),
        method("fill", 1, array_fill),
        method("copyWithin", 2, array_copy_within),
        method("toLocaleString", 0, array_to_locale_string),
        method("keys", 0, |rt, _, this, _| {
            let target = tri!(this_array(&this, "keys"));
            NResult::ok(iterator_object(
                rt,
                ArrayCursor::cursor(rt, target, Mode::Keys),
            ))
        }),
        method("values", 0, |rt, _, this, _| {
            let target = tri!(this_array(&this, "values"));
            NResult::ok(iterator_object(
                rt,
                ArrayCursor::cursor(rt, target, Mode::Values),
            ))
        }),
        method("entries", 0, |rt, _, this, _| {
            let target = tri!(this_array(&this, "entries"));
            NResult::ok(iterator_object(
                rt,
                ArrayCursor::cursor(rt, target, Mode::Entries),
            ))
        }),
        method("flatMap", 1, array_flat_map),
    ];
    table.extend(callback_methods(
        "Array",
        Elements {
            receiver: Rc::new(this_array),
            length: Rc::new(|o| o.array_len()),
            get: Rc::new(array_element),
            wrap: Rc::new(|rt, target, items| {
                let proto = target.proto().unwrap_or_else(|| rt.builtins.array.clone());
                Ok(Value::Object(Obj::array_holes(&proto, items)))
            }),
        },
    ));
    methods(&b.function, &proto, table);
    let values = get(&proto, &PropKey::str("values")).unwrap_or_default();
    define(&proto, PropKey::Sym(Sym::Iterator), values, HIDDEN);
    Value::Object(array)
}

/// An array element, or `None` for a hole or an index past the end.
pub fn array_element(target: &Obj, index: usize) -> Option<Value> {
    target
        .array_data()
        .and_then(|a| a.borrow().items.get(index).cloned().flatten())
}
