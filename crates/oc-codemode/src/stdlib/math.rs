//! `Math`: constants, the numeric methods, `random`, and `sumPrecise`. Port of `stdlib/math.ts`. Upstream delegates
//! to the host's `Math`, so each method reproduces JavaScriptCore's computation: the transcendental functions call the
//! platform libm like JavaScriptCore does, and `pow`, `hypot`, `round`, and `sumPrecise` follow its own algorithms.

use crate::interp::Rt;
use crate::interp::coerce::{Hint, with_primitives};
use crate::interp::errors::{JsResult, type_error};
use crate::interp::function::{Method, NResult, arg, constants, method, methods};
use crate::interp::iteration::{self, preserve_consumer_error};
use crate::object::{FROZEN, Obj, define};
use crate::stdlib::number::to_number;
use crate::value::{PropKey, Sym, Value};

mod ops;
mod precise_sum;

pub use ops::{binary, f16round, hypot, max, min, pow, round, sign, unary};
pub use precise_sum::sum_precise;

// Convert only the arguments a method consumes; like JS, extras are ignored (so built-ins work as callbacks
// receiving (element, index, array)).
fn unary_method(name: &'static str) -> Method {
    method(name, 1, move |rt, site, _, args| {
        with_primitives(
            rt,
            site,
            vec![Hint::Number],
            vec![arg(&args, 0)],
            move |p| Ok(Value::Number(unary(name, to_number(&p[0])?))),
        )
    })
}

fn binary_method(name: &'static str) -> Method {
    method(name, 2, move |rt, site, _, args| {
        with_primitives(
            rt,
            site,
            vec![Hint::Number],
            vec![arg(&args, 0), arg(&args, 1)],
            move |p| {
                let a = to_number(&p[0])?;
                let b = to_number(&p[1])?;
                Ok(Value::Number(binary(name, a, b)))
            },
        )
    })
}

fn variadic_method(name: &'static str, op: fn(&[f64]) -> f64) -> Method {
    method(name, 2, move |rt, site, _, args| {
        with_primitives(rt, site, vec![Hint::Number], args, move |p| {
            let values = p.iter().map(to_number).collect::<JsResult<Vec<f64>>>()?;
            Ok(Value::Number(op(&values)))
        })
    })
}

pub fn math_global(rt: &Rt) -> Value {
    let b = &rt.builtins;
    let math = Obj::ordinary(&b.object);
    define(
        &math,
        PropKey::Sym(Sym::ToStringTag),
        Value::from("Math"),
        FROZEN,
    );
    constants(
        &math,
        vec![
            ("PI", Value::Number(std::f64::consts::PI)),
            ("E", Value::Number(std::f64::consts::E)),
            ("LN2", Value::Number(std::f64::consts::LN_2)),
            ("LN10", Value::Number(std::f64::consts::LN_10)),
            ("LOG2E", Value::Number(std::f64::consts::LOG2_E)),
            ("LOG10E", Value::Number(std::f64::consts::LOG10_E)),
            ("SQRT2", Value::Number(std::f64::consts::SQRT_2)),
            ("SQRT1_2", Value::Number(std::f64::consts::FRAC_1_SQRT_2)),
        ],
    );
    let mut table = vec![
        method("random", 0, |_, _, _, _| NResult::ok(rand::random::<f64>())),
        variadic_method("max", max),
        variadic_method("min", min),
        variadic_method("hypot", hypot),
    ];
    for name in ["abs", "acos", "acosh", "asin", "asinh", "atan"] {
        table.push(unary_method(name));
    }
    table.push(binary_method("atan2"));
    for name in [
        "atanh", "floor", "ceil", "round", "trunc", "sign", "sqrt", "cbrt",
    ] {
        table.push(unary_method(name));
    }
    table.push(binary_method("pow"));
    for name in [
        "cos", "cosh", "sin", "sinh", "tan", "tanh", "log", "log2", "log10", "log1p", "exp",
        "expm1", "f16round", "fround", "clz32",
    ] {
        table.push(unary_method(name));
    }
    table.push(binary_method("imul"));
    table.push(method("sumPrecise", 1, |rt, site, _, args| {
        let rt = rt.clone();
        let source = arg(&args, 0);
        NResult::future(async move {
            let Some(cursor) = iteration::iterate(&rt, &source, None, site).await? else {
                return Err(iteration::not_iterable(&source));
            };
            let mut numbers = Vec::new();
            loop {
                let step = cursor.next().await?;
                if step.done {
                    return Ok(Value::Number(sum_precise(&numbers)));
                }
                let checked = match step.value {
                    Value::Number(n) => {
                        numbers.push(n);
                        Ok(())
                    }
                    _ => Err(type_error(
                        "Math.sumPrecise expects an iterable of numbers.",
                    )),
                };
                preserve_consumer_error(&cursor, checked).await?;
            }
        })
    }));
    methods(&b.function, &math, table);
    Value::Object(math)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_sums() {
        assert_eq!(sum_precise(&[1e30, 0.1, -1e30]), 0.1);
        assert_eq!(
            sum_precise(&[1e308, 1e308, 0.1, 0.1, 1e30, 0.1, -1e30, -1e308, -1e308]),
            0.30000000000000004
        );
        assert_eq!(
            sum_precise(&[
                8.98846567431158e307,
                8.988465674311579e307,
                -1.7976931348623157e308
            ]),
            9.9792015476736e291
        );
        assert_eq!(
            sum_precise(&[1.7976931348623157e308, 1.7976931348623157e308]),
            f64::INFINITY
        );
        assert!(sum_precise(&[]).is_sign_negative());
        assert!(!sum_precise(&[-0.0, 0.0]).is_sign_negative());
        assert!(!sum_precise(&[1.0, -1.0]).is_sign_negative());
        assert_eq!(sum_precise(&[5e-324, 5e-324]), 1e-323);
        // The host's xsum port rounds exact negative totals one unit away from zero.
        assert_eq!(
            sum_precise(&[-2.9926782846450805e-180]),
            -2.992678284645081e-180
        );
        assert_eq!(
            sum_precise(&[2.9926782846450805e-180]),
            2.9926782846450805e-180
        );
        assert_eq!(f16round(1.337), 1.3369140625);
        assert_eq!(f16round(65520.0), f64::INFINITY);
        assert_eq!(f16round(65519.99), 65504.0);
        assert_eq!(f16round(2.9802322387695312e-8), 0.0);
        assert_eq!(round(-2.5), -2.0);
        assert!(round(-0.5).is_sign_negative());
    }
}
