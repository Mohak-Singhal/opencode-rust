//! BigInt primitive and constructor. Port of Psychoscript v0.3.0 stdlib/number.ts and runtime/operations.ts.

use std::rc::Rc;

use num_bigint::{BigInt, Sign};
use num_traits::{FromPrimitive, One, ToPrimitive, Zero};

use crate::ast::{BinaryOp, UnaryOp};
use crate::interp::coerce::{Hint, coerce_to_integer, with_primitives};
use crate::interp::errors::{JsResult, range_error, syntax_error, type_error};
use crate::interp::function::{NResult, NativeFn, arg, constructor, method, methods};
use crate::interp::{Rt, describe_value};
use crate::value::{JsStr, Value};

pub const MAX_BIGINT_BITS: u64 = 1 << 20;

fn fits(value: &BigInt) -> bool {
    value.bits() <= MAX_BIGINT_BITS
}

pub fn checked(value: BigInt) -> JsResult<Value> {
    if !fits(&value) {
        return Err(range_error("Maximum BigInt size exceeded"));
    }
    Ok(Value::BigInt(Rc::new(value)))
}

pub fn literal(digits: &Rc<str>) -> JsResult<Value> {
    let value = BigInt::parse_bytes(digits.as_bytes(), 10)
        .ok_or_else(|| syntax_error("Invalid BigInt literal."))?;
    checked(value)
}

fn parse_string(text: &JsStr) -> JsResult<BigInt> {
    let original = text.to_rust();
    let trimmed = original.trim();
    if trimmed.is_empty() {
        return Ok(BigInt::zero());
    }
    let (negative, body) = if let Some(rest) = trimmed.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = trimmed.strip_prefix('+') {
        (false, rest)
    } else {
        (false, trimmed)
    };
    let (radix, digits, prefixed) =
        if let Some(rest) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
            (16, rest, true)
        } else if let Some(rest) = body.strip_prefix("0o").or_else(|| body.strip_prefix("0O")) {
            (8, rest, true)
        } else if let Some(rest) = body.strip_prefix("0b").or_else(|| body.strip_prefix("0B")) {
            (2, rest, true)
        } else {
            (10, body, false)
        };
    // Psychoscript permits signs only on decimal strings.
    if digits.is_empty() || (prefixed && (negative || trimmed.starts_with('+'))) {
        return Err(syntax_error(format!(
            "Cannot convert {} to a BigInt.",
            crate::data::quote(&original.chars().take(64).collect::<String>())
        )));
    }
    let valid = match radix {
        2 => digits.bytes().all(|b| matches!(b, b'0' | b'1')),
        8 => digits.bytes().all(|b| matches!(b, b'0'..=b'7')),
        10 => digits.bytes().all(|b| b.is_ascii_digit()),
        16 => digits.bytes().all(|b| b.is_ascii_hexdigit()),
        _ => false,
    };
    if !valid {
        return Err(syntax_error(format!(
            "Cannot convert {} to a BigInt.",
            crate::data::quote(&original.chars().take(64).collect::<String>())
        )));
    }
    // Cheap pre-parse guards matching upstream: decimal parsing is quadratic, so reject
    // impossible decimal magnitudes long before constructing a BigInt.
    let max_decimal_digits =
        ((MAX_BIGINT_BITS as f64) * std::f64::consts::LOG10_2).ceil() as usize + 1;
    if digits.len() > (MAX_BIGINT_BITS as usize + 2)
        || (radix == 10 && digits.len() > max_decimal_digits)
    {
        return Err(range_error("Maximum BigInt size exceeded"));
    }
    let mut value = BigInt::parse_bytes(digits.as_bytes(), radix)
        .ok_or_else(|| syntax_error("Cannot convert value to a BigInt."))?;
    if negative {
        value = -value;
    }
    if !fits(&value) {
        return Err(range_error("Maximum BigInt size exceeded"));
    }
    Ok(value)
}

fn to_bigint(value: &Value) -> JsResult<BigInt> {
    match value {
        Value::BigInt(n) => Ok((**n).clone()),
        Value::Bool(b) => Ok(if *b { BigInt::one() } else { BigInt::zero() }),
        Value::String(s) => parse_string(s),
        other => Err(type_error(format!(
            "Cannot convert {} to a BigInt.",
            describe_value(other)
        ))),
    }
}

fn number_to_bigint(value: f64) -> JsResult<BigInt> {
    if !value.is_finite() || value.fract() != 0.0 {
        return Err(range_error(format!(
            "The number {} cannot be converted to a BigInt because it is not an integer.",
            crate::number::to_string(value)
        )));
    }
    BigInt::from_f64(value)
        .ok_or_else(|| range_error("Maximum BigInt size exceeded"))
        .and_then(|n| {
            if fits(&n) {
                Ok(n)
            } else {
                Err(range_error("Maximum BigInt size exceeded"))
            }
        })
}

fn to_index(value: &Value) -> JsResult<u64> {
    let index = if value.is_undefined() {
        0.0
    } else {
        if matches!(value, Value::BigInt(_)) {
            return Err(type_error("Cannot convert a BigInt value to a number."));
        }
        coerce_to_integer(value)
    };
    if !(0.0..=9_007_199_254_740_991.0).contains(&index) || !index.is_finite() {
        return Err(range_error(
            "Invalid value: not (convertible to) a safe integer.",
        ));
    }
    Ok(index as u64)
}

fn this_bigint(this: &Value, name: &str) -> JsResult<BigInt> {
    match this {
        Value::BigInt(n) => Ok((**n).clone()),
        _ => Err(type_error(format!(
            "BigInt.prototype.{name} requires that 'this' be a BigInt."
        ))),
    }
}

fn locale_string(value: &BigInt) -> String {
    let text = value.to_string();
    let (sign, digits) = if let Some(rest) = text.strip_prefix('-') {
        ("-", rest)
    } else {
        ("", text.as_str())
    };
    let mut out = String::with_capacity(text.len() + text.len() / 3);
    out.push_str(sign);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn wrap_bits(signed: bool, bits: u64, value: BigInt) -> JsResult<Value> {
    if bits > MAX_BIGINT_BITS {
        if !signed && value.sign() == Sign::Minus {
            return Err(range_error("Maximum BigInt size exceeded"));
        }
        return checked(value);
    }
    if bits == 0 {
        return checked(BigInt::zero());
    }
    let modulus = BigInt::one() << (bits as usize);
    let mut unsigned = value % &modulus;
    if unsigned.sign() == Sign::Minus {
        unsigned += &modulus;
    }
    if signed {
        let sign_bit = BigInt::one() << (bits as usize - 1);
        if unsigned >= sign_bit {
            unsigned -= modulus;
        }
    }
    checked(unsigned)
}

pub fn bigint_global(rt: &Rt) -> Value {
    let b = &rt.builtins;
    let ctor = constructor(
        &b.function,
        &b.bigint,
        "BigInt",
        1,
        NativeFn {
            call: Rc::new(|rt, site, _, args| {
                with_primitives(
                    rt,
                    site,
                    vec![Hint::Number],
                    vec![arg(&args, 0)],
                    move |p| {
                        let value = &p[0];
                        let n = match value {
                            Value::Number(n) => number_to_bigint(*n)?,
                            other => to_bigint(other)?,
                        };
                        checked(n)
                    },
                )
            }),
            construct: None,
            callback: true,
        },
    );
    methods(
        &b.function,
        &ctor,
        vec![
            method("asIntN", 2, |rt, site, _, args| {
                with_primitives(
                    rt,
                    site,
                    vec![Hint::Number, Hint::Number],
                    vec![arg(&args, 0), arg(&args, 1)],
                    |p| {
                        let bits = to_index(&p[0])?;
                        let value = to_bigint(&p[1])?;
                        wrap_bits(true, bits, value)
                    },
                )
            }),
            method("asUintN", 2, |rt, site, _, args| {
                with_primitives(
                    rt,
                    site,
                    vec![Hint::Number, Hint::Number],
                    vec![arg(&args, 0), arg(&args, 1)],
                    |p| {
                        let bits = to_index(&p[0])?;
                        let value = to_bigint(&p[1])?;
                        wrap_bits(false, bits, value)
                    },
                )
            }),
        ],
    );
    methods(
        &b.function,
        &b.bigint,
        vec![
            method("toLocaleString", 0, |_, _, this, _| {
                NResult::Ready(
                    this_bigint(&this, "toLocaleString").map(|n| Value::str(&locale_string(&n))),
                )
            }),
            method("toString", 0, |rt, site, this, args| {
                let value = match this_bigint(&this, "toString") {
                    Ok(v) => v,
                    Err(e) => return NResult::err(e),
                };
                with_primitives(
                    rt,
                    site,
                    vec![Hint::Number],
                    vec![arg(&args, 0)],
                    move |p| {
                        let radix = if p[0].is_undefined() {
                            10
                        } else {
                            if matches!(p[0], Value::BigInt(_)) {
                                return Err(type_error(
                                    "Cannot convert a BigInt value to a number.",
                                ));
                            }
                            let base = coerce_to_integer(&p[0]);
                            if !(2.0..=36.0).contains(&base) {
                                return Err(range_error(
                                    "toString() radix must be between 2 and 36.",
                                ));
                            }
                            base as u32
                        };
                        Ok(Value::str(&value.to_str_radix(radix)))
                    },
                )
            }),
            method("valueOf", 0, |_, _, this, _| {
                NResult::Ready(this_bigint(&this, "valueOf").and_then(checked))
            }),
        ],
    );
    Value::Object(ctor)
}

fn parse_comparison_string(s: &JsStr) -> Option<BigInt> {
    parse_string(s).ok()
}

pub fn loose_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::BigInt(x), Value::BigInt(y)) => x == y,
        (Value::BigInt(x), Value::String(s)) | (Value::String(s), Value::BigInt(x)) => {
            parse_comparison_string(s).is_some_and(|y| x.as_ref() == &y)
        }
        (Value::BigInt(x), Value::Number(n)) | (Value::Number(n), Value::BigInt(x)) => {
            n.is_finite()
                && n.fract() == 0.0
                && BigInt::from_f64(*n).is_some_and(|y| x.as_ref() == &y)
        }
        (Value::BigInt(x), Value::Bool(b)) | (Value::Bool(b), Value::BigInt(x)) => {
            x.as_ref() == &(if *b { BigInt::one() } else { BigInt::zero() })
        }
        (Value::BigInt(_), Value::Undefined | Value::Null)
        | (Value::Undefined | Value::Null, Value::BigInt(_)) => false,
        _ => a.strict_equals(b),
    }
}

fn compare_bigint_number(a: &BigInt, b: f64) -> Option<std::cmp::Ordering> {
    if b.is_nan() {
        return None;
    }
    if b == f64::INFINITY {
        return Some(std::cmp::Ordering::Less);
    }
    if b == f64::NEG_INFINITY {
        return Some(std::cmp::Ordering::Greater);
    }
    if b.fract() == 0.0 {
        if let Some(bi) = BigInt::from_f64(b) {
            return Some(a.cmp(&bi));
        }
    }
    let af = a.to_f64().unwrap_or(if a.sign() == Sign::Minus {
        f64::NEG_INFINITY
    } else {
        f64::INFINITY
    });
    af.partial_cmp(&b)
}

fn relational(op: BinaryOp, lhs: &Value, rhs: &Value) -> bool {
    use std::cmp::Ordering;
    let ord = match (lhs, rhs) {
        (Value::BigInt(a), Value::BigInt(b)) => Some(a.cmp(b)),
        (Value::BigInt(a), Value::Number(b)) => compare_bigint_number(a, *b),
        (Value::Number(a), Value::BigInt(b)) => compare_bigint_number(b, *a).map(Ordering::reverse),
        (Value::BigInt(a), Value::String(s)) => {
            parse_comparison_string(s).map(|b| a.as_ref().cmp(&b))
        }
        (Value::String(s), Value::BigInt(b)) => {
            parse_comparison_string(s).map(|a| a.cmp(b.as_ref()))
        }
        _ => None,
    };
    match (op, ord) {
        (_, None) => false,
        (BinaryOp::Lt, Some(o)) => o == Ordering::Less,
        (BinaryOp::LtEq, Some(o)) => o != Ordering::Greater,
        (BinaryOp::Gt, Some(o)) => o == Ordering::Greater,
        (BinaryOp::GtEq, Some(o)) => o != Ordering::Less,
        _ => false,
    }
}

fn both<'a>(lhs: &'a Value, rhs: &'a Value) -> JsResult<(&'a BigInt, &'a BigInt)> {
    match (lhs, rhs) {
        (Value::BigInt(a), Value::BigInt(b)) => Ok((a.as_ref(), b.as_ref())),
        _ => Err(type_error(
            "Cannot mix BigInt and other types, use explicit conversions.",
        )),
    }
}

fn shift_left(value: &BigInt, shift: &BigInt) -> JsResult<Value> {
    if shift.sign() == Sign::Minus {
        let count = (-shift).to_usize().unwrap_or(usize::MAX);
        if count == usize::MAX {
            return checked(if value.sign() == Sign::Minus {
                BigInt::from(-1)
            } else {
                BigInt::zero()
            });
        }
        return checked(value >> count);
    }
    let count = shift.to_u64().unwrap_or(u64::MAX);
    if value.is_zero() || count == 0 {
        return checked(value.clone());
    }
    if count >= MAX_BIGINT_BITS {
        return Err(range_error("Maximum BigInt size exceeded"));
    }
    checked(value << (count as usize))
}

pub fn binary(op: BinaryOp, lhs: &Value, rhs: &Value) -> Option<JsResult<Value>> {
    use BinaryOp::*;
    if !matches!(lhs, Value::BigInt(_)) && !matches!(rhs, Value::BigInt(_)) {
        return None;
    }
    if op == Add && (matches!(lhs, Value::String(_)) || matches!(rhs, Value::String(_))) {
        return None;
    }
    if matches!(op, Lt | LtEq | Gt | GtEq) {
        return Some(Ok(Value::Bool(relational(op, lhs, rhs))));
    }
    let (a, b) = match both(lhs, rhs) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    Some(match op {
        Add => checked(a + b),
        Sub => checked(a - b),
        Mul => checked(a * b),
        Div => {
            if b.is_zero() {
                Err(range_error("Division by zero"))
            } else {
                checked(a / b)
            }
        }
        Mod => {
            if b.is_zero() {
                Err(range_error("Division by zero"))
            } else {
                checked(a % b)
            }
        }
        Exp => {
            if b.sign() == Sign::Minus {
                Err(range_error("Exponent must be non-negative"))
            } else if b.is_zero() {
                checked(BigInt::one())
            } else if a.is_zero() {
                checked(BigInt::zero())
            } else if a.is_one() {
                checked(BigInt::one())
            } else if *a == BigInt::from(-1) {
                let odd = (b & BigInt::one()) == BigInt::one();
                checked(if odd { BigInt::from(-1) } else { BigInt::one() })
            } else {
                let exp = b.to_u64().unwrap_or(u64::MAX);
                // Enforce the upstream magnitude bound before performing a huge power.
                if exp >= MAX_BIGINT_BITS || exp > u32::MAX as u64 {
                    Err(range_error("Maximum BigInt size exceeded"))
                } else if a.bits().saturating_sub(1).saturating_mul(exp) >= MAX_BIGINT_BITS {
                    Err(range_error("Maximum BigInt size exceeded"))
                } else {
                    checked(a.pow(exp as u32))
                }
            }
        }
        BitAnd => checked(a & b),
        BitOr => checked(a | b),
        BitXor => checked(a ^ b),
        Shl => shift_left(a, b),
        Shr => shift_left(a, &(-b)),
        UShr => Err(type_error(
            "BigInts have no unsigned right shift, use >> instead.",
        )),
        _ => Err(type_error(format!(
            "Unsupported binary operator '{}'.",
            op.as_str()
        ))),
    })
}

pub fn unary(op: UnaryOp, value: &Rc<BigInt>) -> JsResult<Value> {
    match op {
        UnaryOp::Plus => Err(type_error("Cannot convert a BigInt value to a number.")),
        UnaryOp::Minus => checked(-value.as_ref()),
        UnaryOp::BitNot => checked(!value.as_ref()),
        _ => unreachable!("non-numeric unary BigInt handled earlier"),
    }
}
