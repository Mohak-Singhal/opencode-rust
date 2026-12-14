//! Math numeric kernels: libm bindings and the JavaScriptCore-compatible `round`, `pow`, `hypot`, `max`/`min`, `f16round`, and name dispatch.

use crate::number::{to_int32, to_uint32};

mod libm {
    // SAFETY: these are libm functions that take and return plain `f64` values with no pointers or preconditions, so they are declared `safe`.
    unsafe extern "C" {
        pub safe fn acos(x: f64) -> f64;
        pub safe fn acosh(x: f64) -> f64;
        pub safe fn asin(x: f64) -> f64;
        pub safe fn asinh(x: f64) -> f64;
        pub safe fn atan(x: f64) -> f64;
        pub safe fn atan2(y: f64, x: f64) -> f64;
        pub safe fn atanh(x: f64) -> f64;
        pub safe fn cbrt(x: f64) -> f64;
        pub safe fn cos(x: f64) -> f64;
        pub safe fn cosh(x: f64) -> f64;
        pub safe fn sin(x: f64) -> f64;
        pub safe fn sinh(x: f64) -> f64;
        pub safe fn tan(x: f64) -> f64;
        pub safe fn tanh(x: f64) -> f64;
        pub safe fn log(x: f64) -> f64;
        pub safe fn log2(x: f64) -> f64;
        pub safe fn log10(x: f64) -> f64;
        pub safe fn log1p(x: f64) -> f64;
        pub safe fn exp(x: f64) -> f64;
        pub safe fn expm1(x: f64) -> f64;
        pub safe fn pow(x: f64, y: f64) -> f64;
        pub safe fn hypot(x: f64, y: f64) -> f64;
    }
}

/// Math.round: the nearest integer, ties toward +Infinity, keeping -0 for inputs in [-0.5, -0].
pub fn round(x: f64) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    if x > 0.0 && x < 0.5 {
        return 0.0;
    }
    if (-0.5..0.0).contains(&x) {
        return -0.0;
    }
    let floor = x.floor();
    if x - floor >= 0.5 { floor + 1.0 } else { floor }
}

pub fn sign(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 {
        x
    } else {
        x.signum()
    }
}

/// Math.pow as JavaScriptCore computes it: the ECMAScript special cases, `sqrt` for exponents ±0.5, repeated
/// squaring for small non-negative integer exponents, and C `pow` otherwise.
pub fn pow(base: f64, exponent: f64) -> f64 {
    if exponent.is_nan() {
        return f64::NAN;
    }
    if exponent == 0.0 {
        return 1.0;
    }
    let magnitude = base.abs();
    if magnitude == 1.0 && exponent.is_infinite() {
        return f64::NAN;
    }
    if exponent == 0.5 {
        if magnitude == 0.0 {
            return 0.0;
        }
        if magnitude == f64::INFINITY {
            return f64::INFINITY;
        }
        return base.sqrt();
    }
    if exponent == -0.5 {
        if magnitude == 0.0 {
            return f64::INFINITY;
        }
        if magnitude == f64::INFINITY {
            return 0.0;
        }
        return 1.0 / base.sqrt();
    }
    if exponent.fract() == 0.0 && (0.0..=MAX_INTEGER_POW_EXPONENT).contains(&exponent) {
        let mut n = exponent as u32;
        let mut x = base;
        let mut result = 1.0;
        while n != 0 {
            if n & 1 == 1 {
                result *= x;
            }
            x *= x;
            n >>= 1;
        }
        return result;
    }
    libm::pow(base, exponent)
}

const MAX_INTEGER_POW_EXPONENT: f64 = 1000.0;

/// Math.hypot as JavaScriptCore computes it: Infinity wins over NaN; two arguments use C `hypot`, three libstdc++'s
/// `std::hypot(x, y, z)` (`max * sqrt(sum((x / max)^2))`), and more a running fused multiply-add over the largest
/// magnitude seen so far.
pub fn hypot(values: &[f64]) -> f64 {
    if values.iter().any(|v| v.is_infinite()) {
        return f64::INFINITY;
    }
    if values.iter().any(|v| v.is_nan()) {
        return f64::NAN;
    }
    match values {
        [] => 0.0,
        [x] => x.abs(),
        [x, y] => libm::hypot(*x, *y),
        [_, _, _] => {
            let max = values.iter().fold(0f64, |m, v| m.max(v.abs()));
            if max == 0.0 {
                return 0.0;
            }
            let sum = values
                .iter()
                .fold(0f64, |sum, v| sum + (v.abs() / max) * (v.abs() / max));
            max * sum.sqrt()
        }
        _ => {
            let mut max = 0f64;
            let mut sum = 0f64;
            for v in values {
                let a = v.abs();
                if max < a {
                    let scaled = max / a;
                    sum = sum.mul_add(scaled * scaled, 1.0);
                    max = a;
                } else if max != 0.0 {
                    let scaled = a / max;
                    sum = scaled.mul_add(scaled, sum);
                }
            }
            if max == 0.0 {
                return 0.0;
            }
            sum.sqrt() * max
        }
    }
}

pub fn max(values: &[f64]) -> f64 {
    let mut result = f64::NEG_INFINITY;
    for &v in values {
        if v.is_nan() {
            result = f64::NAN;
        } else if !result.is_nan()
            && (v > result || (v == 0.0 && result == 0.0 && result.is_sign_negative()))
        {
            result = v;
        }
    }
    result
}

pub fn min(values: &[f64]) -> f64 {
    let mut result = f64::INFINITY;
    for &v in values {
        if v.is_nan() {
            result = f64::NAN;
        } else if !result.is_nan()
            && (v < result || (v == 0.0 && result == 0.0 && v.is_sign_negative()))
        {
            result = v;
        }
    }
    result
}

/// Math.f16round: round to the nearest IEEE 754 binary16 value (ties to even), directly from the double.
pub fn f16round(x: f64) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    let a = x.abs();
    // Below 2^-14 binary16 is subnormal with a fixed quantum of 2^-24; above, 10 fraction bits.
    let exponent = (((a.to_bits() >> 52) & 0x7ff) as i32 - 1023).max(-14);
    let quantum = 2f64.powi(exponent - 10);
    let rounded = (a / quantum).round_ties_even() * quantum;
    let result = if rounded > 65504.0 {
        f64::INFINITY
    } else {
        rounded
    };
    if x < 0.0 { -result } else { result }
}

pub fn unary(name: &str, x: f64) -> f64 {
    match name {
        "abs" => x.abs(),
        "acos" => libm::acos(x),
        "acosh" => libm::acosh(x),
        "asin" => libm::asin(x),
        "asinh" => libm::asinh(x),
        "atan" => libm::atan(x),
        "atanh" => libm::atanh(x),
        "floor" => x.floor(),
        "ceil" => x.ceil(),
        "round" => round(x),
        "trunc" => x.trunc(),
        "sign" => sign(x),
        "sqrt" => x.sqrt(),
        "cbrt" => libm::cbrt(x),
        "cos" => libm::cos(x),
        "cosh" => libm::cosh(x),
        "sin" => libm::sin(x),
        "sinh" => libm::sinh(x),
        "tan" => libm::tan(x),
        "tanh" => libm::tanh(x),
        "log" => libm::log(x),
        "log2" => libm::log2(x),
        "log10" => libm::log10(x),
        "log1p" => libm::log1p(x),
        "exp" => libm::exp(x),
        "expm1" => libm::expm1(x),
        "f16round" => f16round(x),
        "fround" => x as f32 as f64,
        "clz32" => to_uint32(x).leading_zeros() as f64,
        _ => unreachable!("unknown Math method {name}"),
    }
}

pub fn binary(name: &str, a: f64, b: f64) -> f64 {
    match name {
        "atan2" => libm::atan2(a, b),
        "pow" => pow(a, b),
        "imul" => to_int32(a).wrapping_mul(to_int32(b)) as f64,
        _ => unreachable!("unknown Math method {name}"),
    }
}
