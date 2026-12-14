//! The `Buffer` global: construction from strings, arrays, and buffers, its statics, and `Buffer.prototype`.

use std::rc::Rc;

use super::args::{
    Arg, argument, check_bounds, invalid_type, number_arg, offset_or_zero, out_of_range,
    specific_type,
};
use super::codecs::{byte_length, decode, encode};
use super::host::{NUMERIC, Out, fill, host_method, write_bytes};
use super::{Encoding, encoding, fail, is_encoding};
use crate::interp::coerce::{coerce_to_number, coerce_to_string};
use crate::interp::errors::{ErrorType, JsResult, type_error};
use crate::interp::function::{
    Method, NResult, NativeFn, arg, constructor, method, methods, prototype_from, receiver,
};
use crate::interp::{Rt, describe_value};
use crate::object::{BytesData, HIDDEN, Obj, ObjKind, define, get_str, record, to_uint8};
use crate::value::{JsStr, Value};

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
    .map(|o| o.bytes().unwrap().clone())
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
            method("copyBytesFrom", 3, |rt, _, _, args| {
                let made = (|| -> JsResult<Value> {
                    let view = arg(&args, 0);
                    let Some(bytes) = view.as_object().and_then(|o| o.bytes()) else {
                        let received = if view.as_object().is_some_and(|o| o.is_array()) {
                            "an array".to_string()
                        } else {
                            specific_type(&argument(&view))
                        };
                        return Err(fail(
                            ErrorType::TypeError,
                            format!(
                                "The \"view\" argument must be an instance of TypedArray. Received {received}"
                            ),
                            Some("ERR_INVALID_ARG_TYPE"),
                        ));
                    };
                    let validate = |value: Value, name: &str, default: usize| -> JsResult<usize> {
                        if value.is_undefined() {
                            return Ok(default);
                        }
                        let provided = argument(&value);
                        let n = number_arg(&provided, name)?;
                        if !n.is_finite() || n.fract() != 0.0 {
                            return Err(out_of_range(name, "an integer", &provided));
                        }
                        if !(0.0..=9_007_199_254_740_991.0).contains(&n) {
                            return Err(out_of_range(
                                name,
                                ">= 0 && <= 9007199254740991",
                                &provided,
                            ));
                        }
                        Ok(n as usize)
                    };
                    let start = validate(arg(&args, 1), "offset", 0)?.min(bytes.length);
                    let length = validate(arg(&args, 2), "length", bytes.length - start)?;
                    let end = start.saturating_add(length).min(bytes.length);
                    Ok(buffer_value(rt, bytes.to_vec()[start..end].to_vec()))
                })();
                NResult::Ready(made)
            }),
            method("alloc", 3, |rt, _, _, args| {
                let made = (|| -> JsResult<Value> {
                    let bytes = BytesData::node(vec![0; size(&arg(&args, 0))?]);
                    match arg(&args, 1) {
                        Value::Undefined => {}
                        fill_value => {
                            let fill_value = argument(&fill_value);
                            // Node reads an encoding only after a string fill; after a number it would be an offset.
                            if let Arg::String(_) = fill_value {
                                let name = match encoding(&arg(&args, 2))? {
                                    None => "utf8".to_string(),
                                    Some(_) => coerce_to_string(&arg(&args, 2)).to_rust(),
                                };
                                fill(
                                    &bytes,
                                    &[fill_value, Arg::String(JsStr::from(name.as_str()))],
                                )?;
                            } else {
                                fill(&bytes, &[fill_value])?;
                            }
                        }
                    }
                    Ok(Value::Object(Obj::new(
                        Some(rt.builtins.buffer.clone()),
                        ObjKind::Bytes(bytes),
                    )))
                })();
                NResult::from(made)
            }),
            method("allocUnsafe", 1, |rt, _, _, args| {
                result(size(&arg(&args, 0)).map(|n| buffer_value(rt, vec![0; n])))
            }),
            method("allocUnsafeSlow", 1, |rt, _, _, args| {
                result(size(&arg(&args, 0)).map(|n| buffer_value(rt, vec![0; n])))
            }),
            method("byteLength", 2, |_, _, _, args| {
                if let Value::Object(o) = arg(&args, 0)
                    && let Some(b) = o.bytes()
                {
                    return NResult::ok(Value::Number(b.length as f64));
                }
                let text = coerce_to_string(&arg(&args, 0));
                result(
                    encoding(&arg(&args, 1))
                        .map(|enc| byte_length(text.units(), enc.unwrap_or(Encoding::Utf8)) as f64),
                )
            }),
            method("concat", 2, |rt, _, _, args| {
                let made = (|| -> JsResult<Value> {
                    let list = arg(&args, 0);
                    let items = match &list {
                        Value::Object(o) if o.is_array() => o.array_values(),
                        _ => {
                            return Err(type_error(format!(
                                "Buffer.concat expects an array of Buffers, received {}.",
                                describe_value(&list)
                            )));
                        }
                    };
                    let mut parts = Vec::with_capacity(items.len());
                    for item in &items {
                        match item {
                            Value::Object(o) if o.bytes().is_some() => {
                                parts.push(o.bytes().unwrap().to_vec())
                            }
                            other => {
                                return Err(type_error(format!(
                                    "Buffer.concat expects an array of Buffers, received {} in it.",
                                    describe_value(other)
                                )));
                            }
                        }
                    }
                    let total = match arg(&args, 1) {
                        Value::Undefined => parts.iter().map(Vec::len).sum(),
                        n => size(&n)?,
                    };
                    let mut joined: Vec<u8> = parts.concat();
                    joined.resize(total, 0);
                    Ok(buffer_value(rt, joined))
                })();
                NResult::from(made)
            }),
            method("isBuffer", 1, |_, _, _, args| {
                NResult::ok(Value::Bool(
                    matches!(arg(&args, 0), Value::Object(o) if o.bytes().is_some_and(|b| b.node)),
                ))
            }),
            method("isEncoding", 1, |_, _, _, args| {
                NResult::ok(Value::Bool(is_encoding(&arg(&args, 0))))
            }),
            method("compare", 2, |_, _, _, args| {
                let (Value::Object(a), Value::Object(b)) = (arg(&args, 0), arg(&args, 1)) else {
                    return NResult::err(type_error(
                        "Buffer.compare expects two Buffers or Uint8Arrays.",
                    ));
                };
                let (Some(a), Some(b)) = (a.bytes(), b.bytes()) else {
                    return NResult::err(type_error(
                        "Buffer.compare expects two Buffers or Uint8Arrays.",
                    ));
                };
                NResult::ok(Value::Number(match a.to_vec().cmp(&b.to_vec()) {
                    std::cmp::Ordering::Less => -1.0,
                    std::cmp::Ordering::Equal => 0.0,
                    std::cmp::Ordering::Greater => 1.0,
                }))
            }),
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
            let made = self_bytes(&this, name).and_then(|bytes| {
                let length = bytes.length as f64;
                let clamp = |value: &Value, fallback: f64| -> JsResult<f64> {
                    if value.is_undefined() {
                        return Ok(fallback);
                    }
                    let n = num(value)?.trunc();
                    let n = if n.is_nan() { 0.0 } else { n };
                    Ok(if n < 0.0 {
                        (length + n).max(0.0)
                    } else {
                        n.min(length)
                    })
                };
                let start = clamp(&arg(&args, 0), 0.0)? as usize;
                let end = clamp(&arg(&args, 1), length)? as usize;
                let sub = BytesData {
                    buffer: bytes.buffer.clone(),
                    offset: bytes.offset + start,
                    length: end.saturating_sub(start),
                    node: true,
                };
                Ok(Value::Object(Obj::new(
                    Some(rt.builtins.buffer.clone()),
                    ObjKind::Bytes(sub),
                )))
            });
            NResult::from(made)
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
        method("toString", 3, |_, _, this, args| {
            let made = self_bytes(&this, "toString").and_then(|bytes| {
                let data = bytes.to_vec();
                let len = data.len() as f64;
                // `Math.max(0, start)` and `Math.min(length, end)`: NaN stays NaN.
                let start = if arg(&args, 1).is_undefined() {
                    0.0
                } else {
                    js_max(0.0, num(&arg(&args, 1))?)
                };
                let end = if arg(&args, 2).is_undefined() {
                    len
                } else {
                    js_min(len, num(&arg(&args, 2))?)
                };
                let enc = encoding(&arg(&args, 0))?.unwrap_or(Encoding::Utf8);
                // The host Buffer's `toString(encoding, start, end)`.
                if start >= len {
                    return Ok(Value::str(""));
                }
                let start = if start <= 0.0 || start.is_nan() {
                    0.0
                } else {
                    start.trunc()
                };
                let end = if end > len {
                    len
                } else if end.is_nan() {
                    0.0
                } else {
                    end.trunc()
                };
                if end <= start {
                    return Ok(Value::str(""));
                }
                Ok(Value::String(decode(
                    &data[start as usize..end as usize],
                    enc,
                )))
            });
            NResult::from(made)
        }),
        method("toJSON", 0, |rt, _, this, _| {
            let made = self_bytes(&this, "toJSON").map(|bytes| {
                let data: Vec<Value> = bytes
                    .to_vec()
                    .into_iter()
                    .map(|b| Value::Number(b as f64))
                    .collect();
                Value::Object(record(
                    &rt.builtins.object,
                    vec![
                        ("type", Value::str("Buffer")),
                        ("data", Value::Object(Obj::array(&rt.builtins.array, data))),
                    ],
                ))
            });
            NResult::from(made)
        }),
        view_method("slice"),
        view_method("subarray"),
        method("equals", 1, |_, _, this, args| {
            let made = self_bytes(&this, "equals").and_then(|bytes| {
                let other = arg(&args, 0);
                match &other {
                    Value::Object(o) if o.bytes().is_some() => {
                        Ok(Value::Bool(bytes.to_vec() == o.bytes().unwrap().to_vec()))
                    }
                    _ => Err(type_error(format!(
                        "The \"otherBuffer\" argument must be an instance of Buffer or Uint8Array. Received {}",
                        describe_value(&other)
                    ))),
                }
            });
            NResult::from(made)
        }),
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
            use num_traits::ToPrimitive;
            let made = (|| -> JsResult<Value> {
                let buf = self_bytes(&this, name)?;
                if write {
                    let raw = arg(&args, 0);
                    let Value::BigInt(value) = raw else {
                        return Err(invalid_type("value", "of type bigint", &argument(&raw)));
                    };
                    let bits = if signed { value.to_i64().map(|v| v as u64) } else { value.to_u64() };
                    let bits = bits.ok_or_else(|| {
                        let text = value.to_string();
                        let (sign, digits) = if let Some(d) = text.strip_prefix('-') { ("-", d) } else { ("", text.as_str()) };
                        let mut formatted = String::from(sign);
                        for (i,c) in digits.chars().enumerate() {
                            if digits.len()>9 && i>0 && (digits.len()-i)%3==0 {formatted.push('_');}
                            formatted.push(c);
                        }
                        let range = if signed { ">= -(2n ** 63n) and < 2n ** 63n" } else { ">= 0n and < 2n ** 64n" };
                        fail(ErrorType::RangeError, format!("The value of \"value\" is out of range. It must be {range}. Received {formatted}n"), Some("ERR_OUT_OF_RANGE"))
                    })?;
                    let offset = offset_or_zero(Some(&argument(&arg(&args,1))));
                    let at = check_bounds(&offset, buf.length, 7)?;
                    let bytes = if little { bits.to_le_bytes() } else { bits.to_be_bytes() };
                    write_bytes(&buf, at, &bytes);
                    Ok(Value::Number((at+8) as f64))
                } else {
                    let offset = offset_or_zero(Some(&argument(&arg(&args,0))));
                    let at = check_bounds(&offset, buf.length, 7)?;
                    let bytes: [u8;8] = buf.to_vec()[at..at+8].try_into().expect("validated buffer range");
                    if signed {
                        let n = if little { i64::from_le_bytes(bytes) } else { i64::from_be_bytes(bytes) };
                        crate::stdlib::bigint::checked(num_bigint::BigInt::from(n))
                    } else {
                        let n = if little { u64::from_le_bytes(bytes) } else { u64::from_be_bytes(bytes) };
                        crate::stdlib::bigint::checked(num_bigint::BigInt::from(n))
                    }
                }
            })();
            NResult::Ready(made)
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
