//! Node's argument checks and error texts for Buffer methods (each error carries Node's `code`).

use std::rc::Rc;

use super::fail;
use super::global::utf8_text;
use crate::interp::coerce::coerce_to_number;
use crate::interp::errors::{ErrorType, JsResult, Thrown, type_error};
use crate::number;
use crate::object::BytesData;
use crate::value::{JsStr, Value};

/// A value as it reaches a host Buffer method (upstream `argument`).
#[derive(Clone)]
pub(super) enum Arg {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    BigInt(Rc<num_bigint::BigInt>),
    String(JsStr),
    Symbol(String),
    Bytes(BytesData),
}

pub(super) fn argument(value: &Value) -> Arg {
    match value {
        Value::Undefined => Arg::Undefined,
        Value::Null => Arg::Null,
        Value::Bool(b) => Arg::Bool(*b),
        Value::Number(n) => Arg::Number(*n),
        Value::BigInt(n) => Arg::BigInt(n.clone()),
        Value::String(s) => Arg::String(s.clone()),
        Value::Symbol(s) => Arg::Symbol(s.description().to_string()),
        Value::Object(o) if o.bytes().is_some() => Arg::Bytes(
            o.bytes()
                .expect("the guard checked bytes() is Some")
                .clone(),
        ),
        other => Arg::Number(coerce_to_number(other)),
    }
}

/// `+value`.
pub(super) fn to_number(value: &Arg) -> JsResult<f64> {
    Ok(match value {
        Arg::Undefined => f64::NAN,
        Arg::Null => 0.0,
        Arg::Bool(b) => *b as u8 as f64,
        Arg::Number(n) => *n,
        Arg::BigInt(_) => {
            return Err(type_error(
                "Conversion from 'BigInt' to 'number' is not allowed.",
            ));
        }
        Arg::String(s) => number::string_to_number(s.units()),
        Arg::Symbol(_) => return Err(type_error("Cannot convert a symbol to a number")),
        Arg::Bytes(b) => number::string_to_number(utf8_text(&b.to_vec()).units()),
    })
}

pub(super) fn number_text(n: f64) -> String {
    if n == 0.0 && n.is_sign_negative() {
        "-0".into()
    } else {
        number::to_string(n)
    }
}

/// Node's `determineSpecificType`, for "Received ..." in a type error.
pub(super) fn specific_type(value: &Arg) -> String {
    match value {
        Arg::Undefined => "undefined".into(),
        Arg::Null => "null".into(),
        Arg::Bool(b) => format!("type boolean ({b})"),
        Arg::Number(n) => format!("type number ({})", number::to_string(*n)),
        Arg::BigInt(n) => format!("type bigint ({n}n)"),
        Arg::Symbol(d) => format!("type symbol ({d})"),
        Arg::Bytes(_) => "an instance of Buffer".into(),
        Arg::String(s) => {
            let mut text = s.to_rust();
            if s.units().len() > 28 {
                text = format!("{}...", String::from_utf16_lossy(&s.units()[..25]));
            }
            if text.contains('\'') {
                format!("type string ({})", crate::data::quote(&text))
            } else {
                format!("type string ('{text}')")
            }
        }
    }
}

/// Node's numbers in "Received ...": integers past 2^32 with `_` separators.
fn received_number(n: f64) -> String {
    let text = number_text(n);
    if n.fract() != 0.0 || n.abs() <= 4_294_967_296.0 || !n.is_finite() {
        return text;
    }
    let (sign, digits) = text.split_at(if text.starts_with('-') { 1 } else { 0 });
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push('_');
        }
        out.push(c);
    }
    format!("{sign}{out}")
}

pub(super) fn received(value: &Arg) -> String {
    match value {
        Arg::Number(n) => received_number(*n),
        Arg::String(s) => format!("'{}'", s.to_rust()),
        other => specific_type(other).trim_start_matches("type ").to_string(),
    }
}

pub(super) fn invalid_type(name: &str, expected: &str, value: &Arg) -> Thrown {
    fail(
        ErrorType::TypeError,
        format!(
            "The \"{name}\" argument must be {expected}. Received {}",
            specific_type(value)
        ),
        Some("ERR_INVALID_ARG_TYPE"),
    )
}

pub(super) fn out_of_range(name: &str, range: &str, value: &Arg) -> Thrown {
    fail(
        ErrorType::RangeError,
        format!(
            "The value of \"{name}\" is out of range. It must be {range}. Received {}",
            received(value)
        ),
        Some("ERR_OUT_OF_RANGE"),
    )
}

/// `validateNumber(value, name)`.
pub(super) fn number_arg(value: &Arg, name: &str) -> JsResult<f64> {
    match value {
        Arg::Number(n) => Ok(*n),
        other => Err(invalid_type(name, "of type number", other)),
    }
}

/// `validateInteger(value, name, min, max)` (Node's `validateOffset`).
pub(super) fn integer_arg(value: &Arg, name: &str, min: f64, max: f64) -> JsResult<f64> {
    let n = number_arg(value, name)?;
    if !(n.is_finite() && n.fract() == 0.0) {
        return Err(out_of_range(name, "an integer", value));
    }
    if n < min || n > max {
        return Err(out_of_range(
            name,
            &format!(">= {} && <= {}", number_text(min), number_text(max)),
            value,
        ));
    }
    Ok(n)
}

/// Node's `boundsError`.
pub(super) fn bounds_error(value: &Arg, length: f64, kind: Option<&str>) -> Thrown {
    let name = kind.unwrap_or("offset");
    let n = match value {
        Arg::Number(n) => *n,
        other => return invalid_type(name, "of type number", other),
    };
    if n.floor() != n {
        return out_of_range(name, "an integer", value);
    }
    if length < 0.0 {
        return fail(
            ErrorType::RangeError,
            "Attempt to access memory outside buffer bounds",
            Some("ERR_BUFFER_OUT_OF_BOUNDS"),
        );
    }
    out_of_range(
        name,
        &format!(
            ">= {} and <= {}",
            if kind.is_some() { 1 } else { 0 },
            number_text(length)
        ),
        value,
    )
}

/// The byte index an offset names, or `None` when `buf[offset]` would be `undefined`.
pub(super) fn index(offset: f64, len: usize) -> Option<usize> {
    (offset.fract() == 0.0 && offset >= 0.0 && offset < len as f64).then_some(offset as usize)
}

/// `checkBounds(buf, offset, byteLength)` (the last byte read or written is `offset + byteLength`).
pub(super) fn check_bounds(offset: &Arg, len: usize, byte_length: usize) -> JsResult<usize> {
    let n = number_arg(offset, "offset")?;
    match (index(n, len), index(n + byte_length as f64, len)) {
        (Some(i), Some(_)) => Ok(i),
        _ => Err(bounds_error(
            offset,
            len as f64 - (byte_length as f64 + 1.0),
            None,
        )),
    }
}

/// An optional offset defaulting to 0 (`offset = 0`).
pub(super) fn offset_or_zero(value: Option<&Arg>) -> Arg {
    match value {
        None | Some(Arg::Undefined) => Arg::Number(0.0),
        Some(v) => v.clone(),
    }
}

pub(super) fn arg_at(args: &[Arg], i: usize) -> Arg {
    args.get(i).cloned().unwrap_or(Arg::Undefined)
}
