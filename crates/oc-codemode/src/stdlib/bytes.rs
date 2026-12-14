//! `Uint8Array`, `TextEncoder`, and `TextDecoder`. Port of `stdlib/bytes.ts`.
//!
//! A Uint8Array is a [`BytesData`] view over a shared buffer (`subarray` shares it). Upstream delegates the element
//! work to the host typed array; the index arithmetic, clamping, base64/hex codecs, and UTF-8 codec here follow the
//! same JS semantics. The callback methods and the comparator sort are the shared `Array` helpers
//! (`stdlib::array::callback_methods` and `sort_array`), as upstream reuses `callbackMethods` and `sortArray`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use crate::interp::callback::{Callback, apply_collection_callback};
use crate::interp::coerce::{coerce_to_integer, coerce_to_number, coerce_to_string};
use crate::interp::errors::{JsResult, range_error, syntax_error, type_error};
use crate::interp::function::{
    Method, NResult, NativeFn, arg, constructor, method, methods, prototype_from, receiver,
    requires_new,
};
use crate::interp::iteration::{ArrayCursor, Mode, iterate, iterator_object};
use crate::interp::limits::{check_array_length, check_string_length};
use crate::interp::{Rt, Site, describe_value};
use crate::object::{
    BytesData, FROZEN, Getter, HIDDEN, Obj, ObjData, ObjKind, define, define_accessor, get,
    get_str, to_uint8,
};
use crate::stdlib::array::{Elements, sort_array};
use crate::value::{JsStr, PropKey, Sym, Value};

mod codecs;
mod text;

use codecs::{
    Base64Alphabet, LastChunkHandling, base64_options, encode_base64_options, from_base64,
    from_hex, option_text, to_hex,
};
pub use codecs::{base64_digit, encode_base64};
pub use text::{text_decoder_global, text_encoder_global};

fn bytes_obj(proto: &Obj, bytes: Vec<u8>) -> Obj {
    Obj::new(Some(proto.clone()), ObjKind::Bytes(BytesData::new(bytes)))
}

fn view_of(o: &Obj) -> &BytesData {
    o.bytes().expect("receiver checked")
}

/// The bytes a Uint8Array, array, iterable of numbers, or (when allowed) array-like describes; each value wraps to a byte.
/// As in TypedArray.from, a mapper sees the original values, after the source is consumed in full.
async fn collect_bytes(
    rt: &Rt,
    source: &Value,
    name: &str,
    site: Site,
    mapper: Option<(Callback, Value)>,
    allow_array_like: bool,
) -> JsResult<Vec<u8>> {
    if let Value::Object(o) = source
        && let Some(b) = o.bytes()
        && mapper.is_none()
    {
        return Ok(b.to_vec());
    }
    let mut values: Vec<Value> = Vec::new();
    if let Some(cursor) = iterate(rt, source, None, site).await? {
        loop {
            let step = cursor.next().await?;
            if step.done {
                break;
            }
            values.push(step.value);
            check_array_length(values.len() as f64)?;
        }
    } else if allow_array_like && !source.is_nullish() && !matches!(source, Value::Tool(_)) {
        // ECMAScript TypedArray(object) and TypedArray.from(source) fall back to array-like
        // indexing (ToLength(length)) when @@iterator is absent; non-string primitives ToObject
        // to wrappers with undefined length (0 elements).
        if let Value::Object(o) = source {
            let raw_length = get_str(o, "length")?;
            if matches!(raw_length, Value::BigInt(_)) {
                return Err(type_error("Cannot convert a BigInt value to a number."));
            }
            let length = coerce_to_integer(&raw_length).max(0.0);
            check_array_length(length)?;
            let len = length as usize;
            values.reserve(len);
            for index in 0..len {
                values.push(get(o, &PropKey::Str(JsStr::from(index.to_string())))?);
            }
        }
    } else {
        return Err(type_error(format!(
            "{name} expects a Uint8Array, an array, or an iterable of numbers, received {}.",
            describe_value(source)
        )));
    }
    if let Some((apply, this_arg)) = mapper {
        let mut mapped = Vec::with_capacity(values.len());
        for (index, value) in values.into_iter().enumerate() {
            mapped.push(
                apply(
                    rt,
                    vec![value, Value::Number(index as f64)],
                    this_arg.clone(),
                    site,
                )
                .await?,
            );
        }
        values = mapped;
    }
    values
        .iter()
        .map(|v| crate::stdlib::number::to_number(v).map(to_uint8))
        .collect()
}

/// Uint8Array cannot contain NaN, so non-number search values never match a byte.
fn search_value(value: &Value) -> f64 {
    match value {
        Value::Number(n) => *n,
        _ => f64::NAN,
    }
}

/// An optional integer argument: `undefined` stays absent, anything else is ToIntegerOrInfinity.
fn opt_number(value: &Value) -> Option<f64> {
    if value.is_undefined() {
        None
    } else {
        Some(coerce_to_integer(value))
    }
}

/// A relative index (`slice`, `subarray`, `fill`) resolved against `len`.
fn relative(value: Option<f64>, len: usize, default: usize) -> usize {
    match value {
        None => default,
        Some(n) if n < 0.0 => (len as f64 + n).max(0.0) as usize,
        Some(n) => n.min(len as f64) as usize,
    }
}

fn join(bytes: &[u8], separator: &JsStr) -> JsResult<JsStr> {
    let mut out: Vec<u16> = Vec::new();
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 {
            out.extend_from_slice(separator.units());
        }
        out.extend(b.to_string().encode_utf16());
        check_string_length(out.len())?;
    }
    Ok(JsStr::from_units(out))
}

fn bytes_receiver(this: &Value, name: &str) -> JsResult<Obj> {
    receiver(this, &format!("Uint8Array.prototype.{name}"), |o| {
        o.bytes().is_some()
    })
}

/// The Array callback methods over a byte view (upstream `callbackMethods(ctx, "Uint8Array", ...)`).
fn callback_methods() -> Vec<Method> {
    crate::stdlib::array::callback_methods(
        "Uint8Array",
        Elements {
            receiver: Rc::new(bytes_receiver),
            length: Rc::new(|o| view_of(o).length),
            get: Rc::new(|o, index| view_of(o).get(index).map(|b| Value::Number(b as f64))),
            wrap: Rc::new(|rt, target, values| {
                let bytes: JsResult<Vec<u8>> = values
                    .iter()
                    .map(|v| {
                        crate::stdlib::number::to_number(&v.clone().unwrap_or_default())
                            .map(to_uint8)
                    })
                    .collect();
                let bytes = bytes?;
                let is_buffer = target.bytes().is_some_and(|bytes| bytes.node);
                let (prototype, data) = if is_buffer {
                    (&rt.builtins.buffer, BytesData::node(bytes))
                } else {
                    (&rt.builtins.uint8_array, BytesData::new(bytes))
                };
                Ok(Value::Object(Obj::new(
                    Some(prototype.clone()),
                    ObjKind::Bytes(data),
                )))
            }),
        },
    )
}

pub fn uint8_array_global(rt: &Rt) -> Value {
    let proto = rt.builtins.uint8_array.clone();
    let fp = rt.builtins.function.clone();
    let construct_proto = proto.clone();
    let ctor = constructor(
        &fp,
        &proto,
        "Uint8Array",
        3,
        NativeFn {
            call: requires_new("Uint8Array"),
            construct: Some(Rc::new(move |rt, site, args, new_target| {
                let into = prototype_from(&new_target, &construct_proto);
                let source = arg(&args, 0);
                // Upstream tests `typeof source === "object"`, which every interpreter object (functions included)
                // and tool reference passes.
                if matches!(source, Value::Object(_) | Value::Tool(_)) {
                    let rt = rt.clone();
                    return NResult::future(async move {
                        let bytes =
                            collect_bytes(&rt, &source, "new Uint8Array(...)", site, None, true)
                                .await?;
                        Ok(Value::Object(bytes_obj(&into, bytes)))
                    });
                }
                let requested_length = if source.is_undefined() {
                    0.0
                } else {
                    match crate::stdlib::number::to_number(&source) {
                        Ok(n) => n,
                        Err(e) => return NResult::err(e),
                    }
                };
                if !requested_length.is_finite() || requested_length < 0.0 {
                    return NResult::err(range_error(format!(
                        "Invalid typed array length: {}",
                        coerce_to_string(&source).to_rust()
                    )));
                }
                // Typed array lengths use ToIndex, which truncates finite fractions toward zero.
                let length = requested_length.trunc();
                if let Err(e) = check_array_length(length) {
                    return NResult::err(e);
                }
                NResult::ok(Value::Object(bytes_obj(&into, vec![0; length as usize])))
            })),
            callback: true,
        },
    );
    let decode = |name: &'static str| -> Method {
        method(name, 1, move |rt, _, _, args| {
            let Value::String(text) = arg(&args, 0) else {
                return NResult::err(type_error(format!("Uint8Array.{name} expects a string.")));
            };
            let decoded = if name == "fromHex" {
                Ok(from_hex(text.units()))
            } else {
                let options = match base64_options(&arg(&args, 1), "Uint8Array.fromBase64") {
                    Ok(options) => options,
                    Err(error) => return NResult::err(error),
                };
                let alphabet = match option_text(
                    options.as_ref(),
                    "alphabet",
                    &["base64", "base64url"],
                    "Uint8Array.fromBase64",
                ) {
                    Ok("base64") => Base64Alphabet::Standard,
                    Ok(_) => Base64Alphabet::Url,
                    Err(error) => return NResult::err(error),
                };
                let handling = match option_text(
                    options.as_ref(),
                    "lastChunkHandling",
                    &["loose", "strict", "stop-before-partial"],
                    "Uint8Array.fromBase64",
                ) {
                    Ok("strict") => LastChunkHandling::Strict,
                    Ok("stop-before-partial") => LastChunkHandling::StopBeforePartial,
                    Ok(_) => LastChunkHandling::Loose,
                    Err(error) => return NResult::err(error),
                };
                Ok(from_base64(text.units(), alphabet, handling))
            };
            match decoded {
                Ok(Some(bytes)) => {
                    NResult::ok(Value::Object(bytes_obj(&rt.builtins.uint8_array, bytes)))
                }
                Ok(None) => NResult::err(syntax_error(format!(
                    "Uint8Array.{name}: the string is not valid {}.",
                    if name == "fromHex" { "hex" } else { "base64" }
                ))),
                Err(error) => NResult::err(error),
            }
        })
    };
    methods(
        &fp,
        &ctor,
        vec![
            method("from", 1, |rt, site, _, args| {
                let mapper = match arg(&args, 1) {
                    Value::Undefined => None,
                    mapper => match apply_collection_callback(&mapper, "Uint8Array.from") {
                        Ok(apply) => Some((apply, arg(&args, 2))),
                        Err(e) => return NResult::err(e),
                    },
                };
                let rt = rt.clone();
                NResult::future(async move {
                    let bytes =
                        collect_bytes(&rt, &arg(&args, 0), "Uint8Array.from", site, mapper, true)
                            .await?;
                    Ok(Value::Object(bytes_obj(&rt.builtins.uint8_array, bytes)))
                })
            }),
            method("of", 0, |rt, _, _, args| {
                let bytes: JsResult<Vec<u8>> = args
                    .iter()
                    .map(|v| crate::stdlib::number::to_number(v).map(to_uint8))
                    .collect();
                NResult::Ready(bytes.map(|b| Value::Object(bytes_obj(&rt.builtins.uint8_array, b))))
            }),
            decode("fromBase64"),
            decode("fromHex"),
        ],
    );
    define(&ctor, "BYTES_PER_ELEMENT", Value::Number(1.0), FROZEN);
    define(&proto, "BYTES_PER_ELEMENT", Value::Number(1.0), FROZEN);

    let length: Getter = Rc::new(|this| {
        Ok(Value::Number(
            view_of(&bytes_receiver(this, "length")?).length as f64,
        ))
    });
    define_accessor(&proto, "length", Some(length), None);
    let byte_length: Getter = Rc::new(|this| {
        Ok(Value::Number(
            view_of(&bytes_receiver(this, "byteLength")?).length as f64,
        ))
    });
    define_accessor(&proto, "byteLength", Some(byte_length), None);
    let mut table = vec![
        method("at", 1, |_, _, this, args| {
            NResult::from(bytes_receiver(&this, "at").map(|o| {
                let view = view_of(&o);
                let n = opt_number(&arg(&args, 0)).unwrap_or(0.0);
                let k = if n >= 0.0 { n } else { view.length as f64 + n };
                if k < 0.0 || k >= view.length as f64 {
                    Value::Undefined
                } else {
                    view.get(k as usize)
                        .map(|b| Value::Number(b as f64))
                        .unwrap_or_default()
                }
            }))
        }),
        method("slice", 2, |rt, _, this, args| {
            NResult::from(bytes_receiver(&this, "slice").map(|o| {
                let view = view_of(&o);
                let start = relative(opt_number(&arg(&args, 0)), view.length, 0);
                let end = relative(opt_number(&arg(&args, 1)), view.length, view.length);
                let bytes = view.to_vec();
                let slice = if start < end {
                    bytes[start..end].to_vec()
                } else {
                    Vec::new()
                };
                Value::Object(bytes_obj(&rt.builtins.uint8_array, slice))
            }))
        }),
        // A view on the same bytes, as in JS: writes through one are visible through the other.
        method("subarray", 2, |rt, _, this, args| {
            NResult::from(bytes_receiver(&this, "subarray").map(|o| {
                let view = view_of(&o);
                let start = relative(opt_number(&arg(&args, 0)), view.length, 0);
                let end = relative(opt_number(&arg(&args, 1)), view.length, view.length);
                let sub = BytesData {
                    buffer: view.buffer.clone(),
                    offset: view.offset + start,
                    length: end.saturating_sub(start),
                    node: false,
                };
                Value::Object(Obj::new(
                    Some(rt.builtins.uint8_array.clone()),
                    ObjKind::Bytes(sub),
                ))
            }))
        }),
        method("set", 1, |rt, site, this, args| {
            let target = match bytes_receiver(&this, "set") {
                Ok(t) => t,
                Err(e) => return NResult::err(e),
            };
            let offset = opt_number(&arg(&args, 1)).unwrap_or(0.0);
            let rt = rt.clone();
            NResult::future(async move {
                let source =
                    collect_bytes(&rt, &arg(&args, 0), "Uint8Array.set", site, None, false).await?;
                let view = view_of(&target);
                if !(offset.is_finite() && offset >= 0.0)
                    || source.len() as f64 + offset > view.length as f64
                {
                    return Err(range_error(
                        "Uint8Array.set: the source does not fit at that offset.",
                    ));
                }
                for (i, b) in source.iter().enumerate() {
                    view.set(offset as usize + i, *b);
                }
                Ok(Value::Undefined)
            })
        }),
        method("fill", 1, |_, _, this, args| {
            NResult::from(bytes_receiver(&this, "fill").map(|o| {
                let view = view_of(&o);
                let value = to_uint8(coerce_to_number(&arg(&args, 0)));
                let start = relative(opt_number(&arg(&args, 1)), view.length, 0);
                let end = relative(opt_number(&arg(&args, 2)), view.length, view.length);
                for i in start..end.max(start) {
                    view.set(i, value);
                }
                Value::Object(o)
            }))
        }),
        method("copyWithin", 2, |_, _, this, args| {
            NResult::from(bytes_receiver(&this, "copyWithin").map(|o| {
                let view = view_of(&o);
                let len = view.length;
                let to = relative(opt_number(&arg(&args, 0)), len, 0);
                let from = relative(opt_number(&arg(&args, 1)), len, 0);
                let final_ = relative(opt_number(&arg(&args, 2)), len, len);
                let count = final_.saturating_sub(from).min(len.saturating_sub(to));
                if count > 0 {
                    let bytes = view.to_vec();
                    for i in 0..count {
                        view.set(to + i, bytes[from + i]);
                    }
                }
                Value::Object(o)
            }))
        }),
        method("reverse", 0, |_, _, this, _| {
            NResult::from(bytes_receiver(&this, "reverse").map(|o| {
                let view = view_of(&o);
                let mut bytes = view.to_vec();
                bytes.reverse();
                for (i, b) in bytes.into_iter().enumerate() {
                    view.set(i, b);
                }
                Value::Object(o)
            }))
        }),
        method("toReversed", 0, |rt, _, this, _| {
            NResult::from(bytes_receiver(&this, "toReversed").map(|o| {
                let mut bytes = view_of(&o).to_vec();
                bytes.reverse();
                Value::Object(bytes_obj(&rt.builtins.uint8_array, bytes))
            }))
        }),
        method("with", 2, |rt, _, this, args| {
            NResult::from(bytes_receiver(&this, "with").and_then(|o| {
                let mut bytes = view_of(&o).to_vec();
                let index = opt_number(&arg(&args, 0)).unwrap_or(0.0);
                let len = bytes.len() as f64;
                let resolved = if index < 0.0 { len + index } else { index };
                if resolved < 0.0 || resolved >= len {
                    return Err(range_error("Uint8Array.with index is out of range."));
                }
                bytes[resolved as usize] = to_uint8(coerce_to_number(&arg(&args, 1)));
                Ok(Value::Object(bytes_obj(&rt.builtins.uint8_array, bytes)))
            }))
        }),
        method("sort", 1, |rt, site, this, args| {
            let target = match bytes_receiver(&this, "sort") {
                Ok(t) => t,
                Err(e) => return NResult::err(e),
            };
            let comparator = arg(&args, 0);
            if comparator.is_undefined() {
                let view = view_of(&target);
                let mut bytes = view.to_vec();
                bytes.sort_unstable();
                for (i, b) in bytes.into_iter().enumerate() {
                    view.set(i, b);
                }
                return NResult::ok(Value::Object(target));
            }
            let rt = rt.clone();
            NResult::future(async move {
                let sorted =
                    sorted_bytes(&rt, &target, &comparator, "Uint8Array.sort", site).await?;
                let view = view_of(&target);
                for (i, b) in sorted.into_iter().enumerate() {
                    view.set(i, b);
                }
                Ok(Value::Object(target))
            })
        }),
        method("toSorted", 1, |rt, site, this, args| {
            let target = match bytes_receiver(&this, "toSorted") {
                Ok(t) => t,
                Err(e) => return NResult::err(e),
            };
            let comparator = arg(&args, 0);
            if comparator.is_undefined() {
                let mut bytes = view_of(&target).to_vec();
                bytes.sort_unstable();
                return NResult::ok(Value::Object(bytes_obj(&rt.builtins.uint8_array, bytes)));
            }
            let rt = rt.clone();
            NResult::future(async move {
                let sorted =
                    sorted_bytes(&rt, &target, &comparator, "Uint8Array.toSorted", site).await?;
                Ok(Value::Object(bytes_obj(&rt.builtins.uint8_array, sorted)))
            })
        }),
        method("indexOf", 1, |_, _, this, args| {
            NResult::from(bytes_receiver(&this, "indexOf").map(|o| {
                let bytes = view_of(&o).to_vec();
                let search = search_value(&arg(&args, 0));
                Value::Number(
                    index_of(&bytes, search, opt_number(&arg(&args, 1)))
                        .map(|i| i as f64)
                        .unwrap_or(-1.0),
                )
            }))
        }),
        method("lastIndexOf", 1, |_, _, this, args| {
            NResult::from(bytes_receiver(&this, "lastIndexOf").map(|o| {
                let bytes = view_of(&o).to_vec();
                let search = search_value(&arg(&args, 0));
                let len = bytes.len() as f64;
                if bytes.is_empty() {
                    return Value::Number(-1.0);
                }
                let n = if args.len() < 2 {
                    len - 1.0
                } else {
                    coerce_to_integer(&arg(&args, 1))
                };
                if n == f64::NEG_INFINITY {
                    return Value::Number(-1.0);
                }
                let mut k = if n >= 0.0 { n.min(len - 1.0) } else { len + n };
                while k >= 0.0 {
                    if bytes[k as usize] as f64 == search {
                        return Value::Number(k);
                    }
                    k -= 1.0;
                }
                Value::Number(-1.0)
            }))
        }),
        method("includes", 1, |_, _, this, args| {
            NResult::from(bytes_receiver(&this, "includes").map(|o| {
                let bytes = view_of(&o).to_vec();
                let search = search_value(&arg(&args, 0));
                Value::Bool(index_of(&bytes, search, opt_number(&arg(&args, 1))).is_some())
            }))
        }),
        method("join", 1, |_, _, this, args| {
            NResult::from(bytes_receiver(&this, "join").and_then(|o| {
                let separator = match arg(&args, 0) {
                    Value::Undefined => JsStr::from(","),
                    other => coerce_to_string(&other),
                };
                Ok(Value::String(join(&view_of(&o).to_vec(), &separator)?))
            }))
        }),
        method("toString", 0, |_, _, this, _| {
            NResult::from(bytes_receiver(&this, "toString").and_then(|o| {
                Ok(Value::String(join(
                    &view_of(&o).to_vec(),
                    &JsStr::from(","),
                )?))
            }))
        }),
        method("toBase64", 0, |_, _, this, args| {
            let made = bytes_receiver(&this, "toBase64").and_then(|o| {
                let options = base64_options(&arg(&args, 0), "Uint8Array.prototype.toBase64")?;
                let alphabet = match option_text(
                    options.as_ref(),
                    "alphabet",
                    &["base64", "base64url"],
                    "Uint8Array.prototype.toBase64",
                )? {
                    "base64" => Base64Alphabet::Standard,
                    _ => Base64Alphabet::Url,
                };
                let omit_padding = options
                    .as_ref()
                    .map(|options| get(options, &PropKey::str("omitPadding")))
                    .transpose()?
                    .is_some_and(|value| value.truthy());
                Ok(Value::from(encode_base64_options(
                    &view_of(&o).to_vec(),
                    alphabet,
                    omit_padding,
                )))
            });
            NResult::from(made)
        }),
        method("toHex", 0, |_, _, this, _| {
            NResult::from(
                bytes_receiver(&this, "toHex").map(|o| Value::from(to_hex(&view_of(&o).to_vec()))),
            )
        }),
        method("keys", 0, |rt, _, this, _| {
            NResult::from(
                bytes_receiver(&this, "keys")
                    .map(|o| iterator_object(rt, ArrayCursor::cursor(rt, o, Mode::Keys))),
            )
        }),
        method("values", 0, |rt, _, this, _| {
            NResult::from(
                bytes_receiver(&this, "values")
                    .map(|o| iterator_object(rt, ArrayCursor::cursor(rt, o, Mode::Values))),
            )
        }),
        method("entries", 0, |rt, _, this, _| {
            NResult::from(
                bytes_receiver(&this, "entries")
                    .map(|o| iterator_object(rt, ArrayCursor::cursor(rt, o, Mode::Entries))),
            )
        }),
    ];
    table.extend(callback_methods());
    for (name, _, call) in &mut table {
        let indexes: &[usize] = match *name {
            "at" => &[0],
            "slice" | "subarray" | "with" => &[0, 1],
            "set" | "includes" | "indexOf" | "lastIndexOf" => &[1],
            "fill" | "copyWithin" => &[0, 1, 2],
            _ => &[],
        };
        if !indexes.is_empty() {
            let original = call.clone();
            *call = Rc::new(move |rt, site, this, args| {
                if indexes
                    .iter()
                    .any(|i| matches!(args.get(*i), Some(Value::BigInt(_))))
                {
                    return NResult::err(type_error("Cannot convert a BigInt value to a number."));
                }
                original(rt, site, this, args)
            });
        }
    }
    methods(&fp, &proto, table);
    let values_fn = get(&proto, &PropKey::str("values")).unwrap_or_default();
    define(&proto, PropKey::Sym(Sym::Iterator), values_fn, HIDDEN);
    Value::Object(ctor)
}

/// Sorts a `Uint8Array`'s bytes with a JS comparator, returning the sorted byte buffer.
async fn sorted_bytes(
    rt: &Rt,
    target: &Obj,
    comparator: &Value,
    name: &'static str,
    site: Site,
) -> JsResult<Vec<u8>> {
    let items: Vec<Value> = view_of(target)
        .to_vec()
        .into_iter()
        .map(|b| Value::Number(b as f64))
        .collect();
    let sorted = sort_array(rt, items, comparator, name, site).await?;
    sorted
        .iter()
        .map(|v| crate::stdlib::number::to_number(v).map(to_uint8))
        .collect()
}

/// TypedArray `indexOf`/`includes` start resolution; bytes never hold NaN, so both reduce to a strict search.
fn index_of(bytes: &[u8], search: f64, from: Option<f64>) -> Option<usize> {
    let len = bytes.len() as f64;
    if bytes.is_empty() {
        return None;
    }
    let n = from.unwrap_or(0.0);
    if n == f64::INFINITY {
        return None;
    }
    let k = if n >= 0.0 { n } else { (len + n).max(0.0) };
    (k as usize..bytes.len()).find(|&i| bytes[i] as f64 == search)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::codemode::{CodeMode, ExecutionLimits};
    use crate::host::NoTools;

    fn eval_json(code: &str) -> serde_json::Value {
        let runtime = CodeMode::new(
            Vec::new(),
            Arc::new(NoTools),
            Vec::new(),
            ExecutionLimits::default(),
        )
        .unwrap();
        runtime.execute_blocking(code).to_json()
    }

    #[test]
    fn uint8_array_array_like_and_host_boundary() {
        let res = eval_json(
            r#"
            const m = (f) => { try { return f() } catch (e) { return e.name } };
            return [
                [...new Uint8Array({ length: 2, 0: 1 })],
                new Uint8Array({ valueOf() { return 2 } }).length,
                [...new Uint8Array(() => 1)],
                [...new Uint8Array(Promise.resolve([1]))],
                [...Uint8Array.from({ length: 2 })],
                [...Uint8Array.from(5)],
                m(() => Uint8Array.from(null)),
                m(() => new Uint8Array([1]).set(1)),
            ]
            "#,
        );
        assert_eq!(res["ok"], true);
        assert_eq!(
            res["value"],
            serde_json::json!([[1, 0], 0, [], [], [0, 0], [], "TypeError", "TypeError"])
        );

        let host = eval_json("return Uint8Array.from(/x/)");
        assert_eq!(host["ok"], false);
        assert_eq!(host["error"]["kind"], "InvalidDataValue");
    }

    #[test]
    fn uint8_array_prototype_es2023_and_byte_length() {
        let res = eval_json(
            r#"
            const m = (f) => { try { return f() } catch (e) { return e.name } };
            const src = new Uint8Array([3, 1, 2]);
            const rev = src.toReversed();
            const rep = src.with(-1, 9);
            const srt = src.toSorted();
            const cw = new Uint8Array([1, 2, 3, 4, 5]).copyWithin(0, 3);
            return [
                src.byteLength,
                [...src],
                [...rev],
                [...rep],
                [...srt],
                [...cw],
                m(() => src.with(5, 1)),
                m(() => src.with(-4, 1)),
            ]
            "#,
        );
        assert_eq!(res["ok"], true);
        assert_eq!(
            res["value"],
            serde_json::json!([
                3,
                [3, 1, 2],
                [2, 1, 3],
                [3, 1, 9],
                [1, 2, 3],
                [4, 5, 3, 4, 5],
                "RangeError",
                "RangeError"
            ])
        );
    }
}
