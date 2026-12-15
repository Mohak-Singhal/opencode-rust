//! `Buffer` static constructors and accessors (extracted from
//! `buffer/global.rs`; registered by `buffer_global` there).

use super::super::args::{
    Arg, argument, check_bounds, invalid_type, number_arg, offset_or_zero, out_of_range,
    specific_type,
};
use super::super::codecs::{byte_length, decode};
use super::super::host::{fill, write_bytes};
use super::super::{Encoding, encoding, fail};
use super::{buffer_value, js_max, js_min, num, result, self_bytes, size};
use crate::interp::coerce::coerce_to_string;
use crate::interp::errors::{ErrorType, JsResult, type_error};
use crate::interp::function::{NResult, arg};
use crate::interp::{Rt, Site, describe_value};
use crate::object::{BytesData, Obj, ObjKind, record};
use crate::value::{JsStr, Value};

pub(super) fn buffer_copy_bytes_from(
    rt: &Rt,
    _site: Site,
    _this: Value,
    args: Vec<Value>,
) -> NResult {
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
                return Err(out_of_range(name, ">= 0 && <= 9007199254740991", &provided));
            }
            Ok(n as usize)
        };
        let start = validate(arg(&args, 1), "offset", 0)?.min(bytes.length);
        let length = validate(arg(&args, 2), "length", bytes.length - start)?;
        let end = start.saturating_add(length).min(bytes.length);
        Ok(buffer_value(rt, bytes.to_vec()[start..end].to_vec()))
    })();
    NResult::Ready(made)
}

pub(super) fn buffer_alloc(rt: &Rt, _site: Site, _this: Value, args: Vec<Value>) -> NResult {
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
}

pub(super) fn buffer_byte_length(_rt: &Rt, _site: Site, _this: Value, args: Vec<Value>) -> NResult {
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
}

pub(super) fn buffer_concat(rt: &Rt, _site: Site, _this: Value, args: Vec<Value>) -> NResult {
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
                Value::Object(o) if o.bytes().is_some() => parts.push(
                    o.bytes()
                        .expect("the guard checked bytes() is Some")
                        .to_vec(),
                ),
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
}

pub(super) fn buffer_compare(_rt: &Rt, _site: Site, _this: Value, args: Vec<Value>) -> NResult {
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
}

pub(super) fn buffer_to_string(_rt: &Rt, _site: Site, this: Value, args: Vec<Value>) -> NResult {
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
}

pub(super) fn buffer_to_json(rt: &Rt, _site: Site, this: Value, _args: Vec<Value>) -> NResult {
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
}

pub(super) fn buffer_equals(_rt: &Rt, _site: Site, this: Value, args: Vec<Value>) -> NResult {
    let made = self_bytes(&this, "equals").and_then(|bytes| {
        let other = arg(&args, 0);
        match &other {
            Value::Object(o) if o.bytes().is_some() => {
                Ok(Value::Bool(bytes.to_vec() == o.bytes().expect("the guard checked bytes() is Some").to_vec()))
            }
            _ => Err(type_error(format!(
                "The \"otherBuffer\" argument must be an instance of Buffer or Uint8Array. Received {}",
                describe_value(&other)
            ))),
        }
    });
    NResult::from(made)
}

/// `slice`/`subarray`: a Buffer view on the same bytes.
pub(super) fn buffer_view(name: &str, rt: &Rt, this: &Value, args: &[Value]) -> NResult {
    let made = self_bytes(this, name).and_then(|bytes| {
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
        let start = clamp(&arg(args, 0), 0.0)? as usize;
        let end = clamp(&arg(args, 1), length)? as usize;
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
}

/// `readBigInt64LE` and its siblings: a 64-bit read or write at an offset.
pub(super) fn buffer_bigint_access(
    name: &str,
    signed: bool,
    little: bool,
    write: bool,
    this: &Value,
    args: &[Value],
) -> NResult {
    use num_traits::ToPrimitive;
    let made = (|| -> JsResult<Value> {
        let buf = self_bytes(this, name)?;
        if write {
            let raw = arg(args, 0);
            let Value::BigInt(value) = raw else {
                return Err(invalid_type("value", "of type bigint", &argument(&raw)));
            };
            let bits = if signed {
                value.to_i64().map(|v| v as u64)
            } else {
                value.to_u64()
            };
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
            let offset = offset_or_zero(Some(&argument(&arg(args, 1))));
            let at = check_bounds(&offset, buf.length, 7)?;
            let bytes = if little {
                bits.to_le_bytes()
            } else {
                bits.to_be_bytes()
            };
            write_bytes(&buf, at, &bytes);
            Ok(Value::Number((at + 8) as f64))
        } else {
            let offset = offset_or_zero(Some(&argument(&arg(args, 0))));
            let at = check_bounds(&offset, buf.length, 7)?;
            let bytes: [u8; 8] = buf.to_vec()[at..at + 8]
                .try_into()
                .expect("validated buffer range");
            if signed {
                let n = if little {
                    i64::from_le_bytes(bytes)
                } else {
                    i64::from_be_bytes(bytes)
                };
                crate::stdlib::bigint::checked(num_bigint::BigInt::from(n))
            } else {
                let n = if little {
                    u64::from_le_bytes(bytes)
                } else {
                    u64::from_be_bytes(bytes)
                };
                crate::stdlib::bigint::checked(num_bigint::BigInt::from(n))
            }
        }
    })();
    NResult::Ready(made)
}
