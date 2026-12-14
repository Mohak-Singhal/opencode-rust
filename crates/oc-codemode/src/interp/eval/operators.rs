//! JavaScript primitive binary operator semantics.

use crate::ast::{BinaryOp, Loc};
use crate::object::has;
use crate::value::Value;

use super::super::coerce::{coerce_to_number, coerce_to_string};
use super::super::errors::{JsResult, invalid_data_at, locate, type_error_at};
use super::super::limits::check_string_length;
use super::primitive_key;

pub(super) fn is_primitive_operator(op: BinaryOp) -> bool {
    use BinaryOp::*;
    matches!(
        op,
        Add | Sub
            | Mul
            | Div
            | Mod
            | Exp
            | Lt
            | LtEq
            | Gt
            | GtEq
            | BitAnd
            | BitOr
            | BitXor
            | Shl
            | Shr
            | UShr
    )
}

/// IsLooselyEqual on values (objects by identity, nullish never coerces the other side).
fn loosely_equal(lhs: &Value, rhs: &Value, node: Loc) -> JsResult<bool> {
    let l_obj = matches!(lhs, Value::Object(_) | Value::Tool(_));
    let r_obj = matches!(rhs, Value::Object(_) | Value::Tool(_));
    if l_obj == r_obj {
        return Ok(if l_obj {
            lhs.strict_equals(rhs)
        } else {
            primitive_loose_equal(lhs, rhs)
        });
    }
    let primitive = if l_obj { rhs } else { lhs };
    if primitive.is_nullish() {
        return Ok(false);
    }
    Err(invalid_data_at(
        "Binary operators require data values.",
        node,
    ))
}

fn primitive_loose_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::BigInt(_), _) | (_, Value::BigInt(_)) => crate::stdlib::bigint::loose_equal(a, b),
        (Value::Undefined | Value::Null, Value::Undefined | Value::Null) => true,
        (Value::Undefined | Value::Null, _) | (_, Value::Undefined | Value::Null) => false,
        (Value::Number(x), Value::String(_)) => *x == coerce_to_number(b),
        (Value::String(_), Value::Number(y)) => coerce_to_number(a) == *y,
        (Value::Bool(_), _) => primitive_loose_equal(&Value::Number(coerce_to_number(a)), b),
        (_, Value::Bool(_)) => primitive_loose_equal(a, &Value::Number(coerce_to_number(b))),
        _ => a.strict_equals(b),
    }
}

/// Binary operators on primitives (or opaque values, which only the identity operators accept).
pub fn apply_binary_operator(op: BinaryOp, lhs: &Value, rhs: &Value, node: Loc) -> JsResult<Value> {
    use BinaryOp::*;
    match op {
        StrictEq => return Ok(Value::Bool(lhs.strict_equals(rhs))),
        StrictNotEq => return Ok(Value::Bool(!lhs.strict_equals(rhs))),
        Eq => return loosely_equal(lhs, rhs, node).map(Value::Bool),
        NotEq => return loosely_equal(lhs, rhs, node).map(|b| Value::Bool(!b)),
        _ => {}
    }
    if op == In
        && let Value::Object(r) = rhs
        && !super::super::references::is_opaque(lhs)
    {
        return Ok(Value::Bool(has(r, &primitive_key(lhs).prop())));
    }
    if super::super::references::is_opaque(lhs) || super::super::references::is_opaque(rhs) {
        return Err(invalid_data_at(
            "Binary operators require data values.",
            node,
        ));
    }
    if (matches!(lhs, Value::BigInt(_)) || matches!(rhs, Value::BigInt(_)))
        && let Some(result) = crate::stdlib::bigint::binary(op, lhs, rhs)
    {
        return result.map_err(|e| locate(e, Some(node)));
    }
    let num = |v: &Value| coerce_to_number(v);
    Ok(match op {
        Add => {
            if matches!(lhs, Value::String(_)) || matches!(rhs, Value::String(_)) {
                let l = coerce_to_string(lhs);
                let r = coerce_to_string(rhs);
                check_string_length(l.len() + r.len())?;
                Value::String(l.concat(&r))
            } else {
                Value::Number(num(lhs) + num(rhs))
            }
        }
        Sub => Value::Number(num(lhs) - num(rhs)),
        Mul => Value::Number(num(lhs) * num(rhs)),
        Div => Value::Number(num(lhs) / num(rhs)),
        Mod => Value::Number(js_mod(num(lhs), num(rhs))),
        Exp => Value::Number(js_pow(num(lhs), num(rhs))),
        Lt | LtEq | Gt | GtEq => Value::Bool(compare(op, lhs, rhs)),
        BitAnd => Value::Number(
            (crate::number::to_int32(num(lhs)) & crate::number::to_int32(num(rhs))) as f64,
        ),
        BitOr => Value::Number(
            (crate::number::to_int32(num(lhs)) | crate::number::to_int32(num(rhs))) as f64,
        ),
        BitXor => Value::Number(
            (crate::number::to_int32(num(lhs)) ^ crate::number::to_int32(num(rhs))) as f64,
        ),
        Shl => Value::Number(
            crate::number::to_int32(num(lhs)).wrapping_shl(crate::number::to_uint32(num(rhs)) & 31)
                as f64,
        ),
        Shr => Value::Number(
            (crate::number::to_int32(num(lhs)) >> (crate::number::to_uint32(num(rhs)) & 31)) as f64,
        ),
        UShr => Value::Number(
            (crate::number::to_uint32(num(lhs)) >> (crate::number::to_uint32(num(rhs)) & 31))
                as f64,
        ),
        In => {
            return Err(type_error_at(
                "The 'in' operator requires a data object on the right-hand side.",
                node,
            ));
        }
        _ => {
            return Err(type_error_at(
                format!("Unsupported binary operator '{}'.", op.as_str()),
                node,
            ));
        }
    })
}

fn compare(op: BinaryOp, lhs: &Value, rhs: &Value) -> bool {
    if let (Value::String(a), Value::String(b)) = (lhs, rhs) {
        return match op {
            BinaryOp::Lt => a < b,
            BinaryOp::LtEq => a <= b,
            BinaryOp::Gt => a > b,
            _ => a >= b,
        };
    }
    let (a, b) = (coerce_to_number(lhs), coerce_to_number(rhs));
    match op {
        BinaryOp::Lt => a < b,
        BinaryOp::LtEq => a <= b,
        BinaryOp::Gt => a > b,
        _ => a >= b,
    }
}

pub fn js_mod(a: f64, b: f64) -> f64 {
    if b.is_infinite() && a.is_finite() {
        return a;
    }
    let r = a % b;
    if r == 0.0 && a.is_sign_negative() {
        -0.0
    } else {
        r
    }
}

pub fn js_pow(a: f64, b: f64) -> f64 {
    crate::stdlib::math::pow(a, b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::JsStr;

    fn evaluate(op: BinaryOp, left: Value, right: Value) -> Value {
        apply_binary_operator(op, &left, &right, Loc::default()).expect("valid primitive operation")
    }

    #[test]
    fn equality_uses_javascript_coercion_only_for_loose_equality() {
        let number = Value::Number(2.0);
        let text = Value::String(JsStr::from("2"));
        assert!(matches!(
            evaluate(BinaryOp::Eq, number.clone(), text.clone()),
            Value::Bool(true)
        ));
        assert!(matches!(
            evaluate(BinaryOp::StrictEq, number, text),
            Value::Bool(false)
        ));
        assert!(matches!(
            evaluate(BinaryOp::Eq, Value::Null, Value::Undefined),
            Value::Bool(true)
        ));
    }

    #[test]
    fn remainder_preserves_negative_zero_and_infinite_divisor() {
        let zero = js_mod(-4.0, 2.0);
        assert_eq!(zero, 0.0);
        assert!(zero.is_sign_negative());
        assert_eq!(js_mod(5.0, f64::INFINITY), 5.0);
        assert!(js_mod(5.0, 0.0).is_nan());
    }

    #[test]
    fn in_operator_requires_an_object() {
        assert!(
            apply_binary_operator(
                BinaryOp::In,
                &Value::Number(1.0),
                &Value::Null,
                Loc::default()
            )
            .is_err()
        );
    }
}
