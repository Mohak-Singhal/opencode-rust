//! The `Buffer` global: construction from strings, arrays, and buffers, its statics, and `Buffer.prototype`.

use std::rc::Rc;

use super::args::{Arg, argument};
use super::codecs::{decode, encode};
use super::host::{NUMERIC, Out, host_method};
use super::{Encoding, encoding, fail, is_encoding};
use crate::interp::coerce::{coerce_to_number, coerce_to_string};
use crate::interp::errors::{ErrorType, JsResult, type_error};
use crate::interp::function::{
    Method, NResult, NativeFn, arg, constructor, method, methods, prototype_from, receiver,
};
use crate::interp::{Rt, describe_value};
use crate::object::{BytesData, HIDDEN, Obj, ObjKind, define, get_str, to_uint8};
use crate::value::{JsStr, Value};

mod statics;

use statics::{
    buffer_alloc, buffer_bigint_access, buffer_byte_length, buffer_compare, buffer_concat,
    buffer_copy_bytes_from, buffer_equals, buffer_to_json, buffer_to_string, buffer_view,
};

/// A Buffer of `bytes`.
pub fn buffer_value(rt: &Rt, bytes: Vec<u8>) -> Value {
    Value::Object(Obj::new(
        Some(rt.builtins.buffer.clone()),
        ObjKind::Bytes(BytesData::node(bytes)),
    ))
}

/// A Buffer's built-in string form: its bytes as UTF-8 text.
pub fn utf8_text(bytes: &[u8]) -> JsStr {
    decode(bytes, Encoding::Utf8)
}

fn self_bytes(this: &Value, name: &str) -> JsResult<BytesData> {
    receiver(this, &format!("Buffer.prototype.{name}"), |o| {
        o.bytes().is_some()
    })
    .map(|o| {
        o.bytes()
            .expect("the receiver check required bytes()")
            .clone()
    })
}

fn bytes_from(value: &Value, second: &Value, third: &Value) -> JsResult<Vec<u8>> {
    if let Value::String(s) = value {
        let enc = encoding(second)?.unwrap_or(Encoding::Utf8);
        return Ok(encode(s.units(), enc));
    }
    if let Value::Object(o) = value {
        if let Some(b) = o.bytes() {
            let bytes = b.to_vec();
            let len = bytes.len() as f64;
            let offset = if second.is_undefined() {
                0.0
            } else {
                num(second)?
            };
            let end = if third.is_undefined() {
                None
            } else {
                Some(offset + num(third)?)
            };
            // TypedArray.prototype.slice(offset, end).
            let relative = |n: f64| {
                let n = if n.is_nan() { 0.0 } else { n.trunc() };
                if n < 0.0 {
                    (len + n).max(0.0)
                } else {
                    n.min(len)
                }
            };
            let start = relative(offset) as usize;
            let stop = end.map(relative).unwrap_or(len) as usize;
            return Ok(if start < stop {
                bytes[start..stop].to_vec()
            } else {
                Vec::new()
            });
        }
        if let ObjKind::Array(_) = o.kind() {
            return o
                .array_values()
                .iter()
                .map(|v| num(v).map(to_uint8))
                .collect();
        }
        let data = get_str(o, "data")?;
        if let (Value::String(t), Value::Object(d)) = (&get_str(o, "type")?, &data)
            && t.to_rust() == "Buffer"
            && d.is_array()
        {
            return d
                .array_values()
                .iter()
                .map(|v| num(v).map(to_uint8))
                .collect();
        }
        if let Value::Number(length) = get_str(o, "length")? {
            let n = if length.is_finite() && length > 0.0 {
                length.trunc() as usize
            } else {
                0
            };
            crate::interp::limits::check_array_length(n as f64)?;
            let mut out = Vec::with_capacity(n);
            for i in 0..n {
                out.push(to_uint8(num(&get_str(o, &i.to_string())?)?));
            }
            return Ok(out);
        }
    }
    Err(fail(
        ErrorType::TypeError,
        format!(
            "The first argument must be of type string or an instance of Buffer, Uint8Array, or Array or an Array-like Object. Received {}",
            describe_value(value)
        ),
        Some("ERR_INVALID_ARG_TYPE"),
    ))
}

/// Upstream's `coerceToNumber`, which throws for a symbol (the host's `Number(symbol)`).
fn num(value: &Value) -> JsResult<f64> {
    match value {
        Value::Symbol(_) => Err(type_error("Cannot convert a symbol to a number")),
        Value::BigInt(_) => Err(type_error("Cannot convert a BigInt value to a number.")),
        other => Ok(coerce_to_number(other)),
    }
}

fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.max(b)
    }
}

fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.min(b)
    }
}

/// `size`: a non-negative integer length.
fn size(value: &Value) -> JsResult<usize> {
    let length = num(value)?;
    if !(length.is_finite() && length.fract() == 0.0) || length < 0.0 {
        return Err(fail(
            ErrorType::RangeError,
            format!(
                "The argument 'size' is invalid. Received {}",
                coerce_to_string(value).to_rust()
            ),
            Some("ERR_OUT_OF_RANGE"),
        ));
    }
    crate::interp::limits::check_array_length(length)?;
    Ok(length as usize)
}

fn result<T>(r: JsResult<T>) -> NResult
where
    T: Into<Value>,
{
    NResult::from(r.map(Into::into))
}

pub fn buffer_global(rt: &Rt) -> Value {
    let proto = rt.builtins.buffer.clone();
    let fp = rt.builtins.function.clone();
    let construct_proto = proto.clone();
    let ctor = constructor(
        &fp,
        &proto,
        "Buffer",
        2,
        NativeFn {
            call: Rc::new(|rt, _, _, args| {
                result(
                    bytes_from(&arg(&args, 0), &arg(&args, 1), &arg(&args, 2))
                        .map(|b| buffer_value(rt, b)),
                )
            }),
            construct: Some(Rc::new(move |_, _, args, new_target| {
                let into = prototype_from(&new_target, &construct_proto);
                result(
                    bytes_from(&arg(&args, 0), &arg(&args, 1), &arg(&args, 2)).map(|b| {
                        Value::Object(Obj::new(Some(into), ObjKind::Bytes(BytesData::node(b))))
                    }),
                )
            })),
            callback: true,
        },
    );
    methods(
        &fp,
        &ctor,
        vec![
            method("from", 3, |rt, _, _, args| {
                result(
                    bytes_from(&arg(&args, 0), &arg(&args, 1), &arg(&args, 2))
                        .map(|b| buffer_value(rt, b)),
                )
            }),
            method("of", 0, |rt, _, _, args| {
                let bytes = args
                    .iter()
                    .map(|v| num(v).map(to_uint8))
                    .collect::<JsResult<Vec<_>>>();
                NResult::Ready(bytes.map(|bytes| buffer_value(rt, bytes)))
            }),
            method("copyBytesFrom", 3, buffer_copy_bytes_from),
            method("alloc", 3, buffer_alloc),
            method("allocUnsafe", 1, |rt, _, _, args| {
                result(size(&arg(&args, 0)).map(|n| buffer_value(rt, vec![0; n])))
            }),
            method("allocUnsafeSlow", 1, |rt, _, _, args| {
                result(size(&arg(&args, 0)).map(|n| buffer_value(rt, vec![0; n])))
            }),
            method("byteLength", 2, buffer_byte_length),
            method("concat", 2, buffer_concat),
            method("isBuffer", 1, |_, _, _, args| {
                NResult::ok(Value::Bool(
                    matches!(arg(&args, 0), Value::Object(o) if o.bytes().is_some_and(|b| b.node)),
                ))
            }),
            method("isEncoding", 1, |_, _, _, args| {
                NResult::ok(Value::Bool(is_encoding(&arg(&args, 0))))
            }),
            method("compare", 2, buffer_compare),
        ],
    );
    define(&ctor, "poolSize", Value::Number(8192.0), HIDDEN);
    // In pinned v2.4.2, Buffer inherits static BYTES_PER_ELEMENT from
    // Uint8Array rather than declaring an own property.
    if let Ok(Value::Object(parent)) = get_str(&rt.builtins.uint8_array, "constructor") {
        ctor.set_proto(Some(parent));
    }

    let view_method = |name: &'static str| -> Method {
        method(name, 2, move |rt, _, this, args| {
            buffer_view(name, rt, &this, &args)
        })
    };
    let delegate = |name: &'static str, length: usize| -> Method {
        method(name, length, move |_, _, this, args| {
            let made = self_bytes(&this, name).and_then(|bytes| {
                let args: Vec<Arg> = args.iter().map(argument).collect();
                Ok(match host_method(name, &bytes, &args)? {
                    Out::This => this.clone(),
                    Out::Value(v) => v,
                })
            });
            NResult::from(made)
        })
    };
    let mut table = vec![
        method("toString", 3, buffer_to_string),
        method("toJSON", 0, buffer_to_json),
        view_method("slice"),
        view_method("subarray"),
        method("equals", 1, buffer_equals),
        delegate("compare", 5),
        delegate("indexOf", 3),
        delegate("lastIndexOf", 3),
        delegate("includes", 3),
        delegate("write", 4),
        delegate("fill", 4),
        delegate("copy", 4),
    ];
    table.extend(NUMERIC.iter().map(|&name| delegate(name, 2)));
    for (name, signed, little, write, length) in [
        ("readBigInt64LE", true, true, false, 2),
        ("readBigInt64BE", true, false, false, 2),
        ("readBigUInt64LE", false, true, false, 2),
        ("readBigUInt64BE", false, false, false, 2),
        ("readBigUint64LE", false, true, false, 2),
        ("readBigUint64BE", false, false, false, 2),
        ("writeBigInt64LE", true, true, true, 2),
        ("writeBigInt64BE", true, false, true, 2),
        ("writeBigUInt64LE", false, true, true, 2),
        ("writeBigUInt64BE", false, false, true, 2),
        ("writeBigUint64LE", false, true, true, 2),
        ("writeBigUint64BE", false, false, true, 2),
    ] {
        table.push(method(name, length, move |_, _, this, args| {
            buffer_bigint_access(name, signed, little, write, &this, &args)
        }));
    }

    methods(&fp, &proto, table);
    Value::Object(ctor)
}

/// The text a Buffer converts to where a string is needed (upstream `BufferObj.toString`).
pub fn to_text(o: &Obj) -> Option<JsStr> {
    let bytes = o.bytes()?;
    bytes.node.then(|| utf8_text(&bytes.to_vec()))
}
