use super::*;

#[test]
fn number_to_string() {
    assert_eq!(to_string(1.0), "1");
    assert_eq!(to_string(0.1 + 0.2), "0.30000000000000004");
    assert_eq!(to_string(1e21), "1e+21");
    assert_eq!(to_string(1e-7), "1e-7");
    assert_eq!(to_string(123456789012345680000.0), "123456789012345680000");
    assert_eq!(to_string(-0.0), "0");
    assert_eq!(to_string(f64::NAN), "NaN");
}

#[test]
fn fixed_and_precision() {
    assert_eq!(to_fixed(1.005, 2), "1.00");
    assert_eq!(to_fixed(0.5, 0), "1");
    assert_eq!(to_fixed(2.5, 0), "3");
    assert_eq!(to_fixed(1.45, 1), "1.4");
    assert_eq!(to_fixed(-1.5, 0), "-2");
    assert_eq!(to_fixed(123.456, 2), "123.46");
    assert_eq!(to_fixed(0.000001, 2), "0.00");
    assert_eq!(to_fixed(1e21, 2), "1e+21");
    assert_eq!(to_precision(123.456, 4), "123.5");
    assert_eq!(to_precision(0.000123, 2), "0.00012");
    assert_eq!(to_precision(123456.0, 2), "1.2e+5");
    assert_eq!(to_precision(1e-7, 1), "1e-7");
    assert_eq!(to_exponential(123456.0, Some(2)), "1.23e+5");
    assert_eq!(to_exponential(123456.0, None), "1.23456e+5");
    assert_eq!(to_exponential(0.0, Some(2)), "0.00e+0");
}

#[test]
// `3.14` is the JavaScript `parseFloat` input under test, not an approximation of PI.
#[allow(clippy::approx_constant)]
fn parsing() {
    let u = |s: &str| s.encode_utf16().collect::<Vec<_>>();
    assert_eq!(string_to_number(&u("  12  ")), 12.0);
    assert_eq!(string_to_number(&u("0x1F")), 31.0);
    assert!(string_to_number(&u("1_000")).is_nan());
    assert_eq!(string_to_number(&u("")), 0.0);
    assert_eq!(string_to_number(&u(".5")), 0.5);
    assert!(string_to_number(&u(".")).is_nan());
    assert_eq!(parse_int(&u("  0x1f"), 0.0), 31.0);
    assert_eq!(parse_int(&u("12px"), 0.0), 12.0);
    assert_eq!(parse_int(&u("11"), 2.0), 3.0);
    assert!(parse_int(&u("z"), 10.0).is_nan());
    assert_eq!(parse_float(&u("3.14abc")), 3.14);
    assert_eq!(parse_float(&u("-.5e1x")), -5.0);
    assert_eq!(parse_float(&u("Infinityx")), f64::INFINITY);
    assert!(parse_float(&u("e5")).is_nan());
}

#[test]
fn radix() {
    assert_eq!(to_radix_string(255.0, 16), "ff");
    assert_eq!(to_radix_string(-255.0, 2), "-11111111");
    assert_eq!(to_radix_string(0.5, 2), "0.1");
    assert_eq!(to_radix_string(3.75, 2), "11.11");
}

#[test]
fn locale() {
    assert_eq!(to_locale_string(1234.5), "1,234.5");
    assert_eq!(to_locale_string(1234567.891), "1,234,567.891");
    assert_eq!(to_locale_string(0.12345), "0.123");
    assert_eq!(to_locale_string(-1000.0), "-1,000");
}
