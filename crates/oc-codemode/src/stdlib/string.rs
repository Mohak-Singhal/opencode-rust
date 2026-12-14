//! `String` and `String.prototype`. Port of `stdlib/string.ts`.
//!
//! Upstream runs every method on the host's (JavaScriptCore's) string implementation after converting the receiver
//! and arguments itself; here the host algorithms are implemented over UTF-16 code units, so lengths, indexes, and
//! lone surrogates behave as in JS. The regular-expression halves (`match`, `matchAll`, `replace`, `search`,
//! `split`) run on [`crate::stdlib::regexp`]. `localeCompare` approximates the ICU root collation JSC uses (see
//! [`locale_compare`]).

use std::rc::Rc;

use icu_collator::{
    Collator, CollatorPreferences,
    options::{AlternateHandling, CaseLevel, CollatorOptions, Strength},
    preferences::{CollationCaseFirst, CollationNumericOrdering},
};
use icu_locale_core::Locale;
use unicode_normalization::UnicodeNormalization;

use crate::data::quote_units;
use crate::interp::callback::{apply_collection_callback, is_supported_callback};
use crate::interp::coerce::{
    Hint, coerce_to_integer, coerce_to_number, coerce_to_string, needs_conversion, primitives,
    to_primitive_string,
};
use crate::interp::errors::{JsResult, invalid_data, range_error, type_error};
use crate::interp::function::{Method, NResult, NativeFn, arg, constructor, fn_, method, methods};
use crate::interp::iteration::{ListCursor, iterator_object, string_code_points};
use crate::interp::limits::{MAX_ARRAY_LENGTH, MAX_STRING_LENGTH, check_array_length};
use crate::interp::references::contains_opaque_reference;
use crate::interp::{Rt, Site};
use crate::number::{to_integer_or_infinity, to_uint32, trim_units};
use crate::object::{HIDDEN, Obj, define, get, index_key};
use crate::stdlib::regexp::{
    MatchOutcome, RegExpData, as_regexp, capture_values, get_substitution, match_to_value,
    replace_matches, replace_with_template, replacer_groups, symbol_match, symbol_match_all,
    symbol_search, symbol_split, to_host_regex,
};
use crate::value::{JsStr, PropKey, Sym, Value};

macro_rules! tri {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(e) => return NResult::err(e),
        }
    };
}

mod collation;
mod patterns;
mod search;
mod units;

pub use collation::locale_compare;
use patterns::{replace_method, split_method, string_match, string_match_all, with_pattern};
use search::{ends_with, includes, last_index_of, searching, starts_with, substr};
use units::{
    Run, clamp, code_point_at, index_of, is_well_formed, normalize, pad, relative,
    replace_string_template, runs, split_string, string_positions, to_lower, to_upper,
    to_well_formed, trim_end, trim_start,
};

// ----- argument helpers -----

/// `checkStringLength` on a JS number (NaN passes, as `NaN > max` is false).
fn check_length(length: f64) -> JsResult<()> {
    if length > MAX_STRING_LENGTH as f64 {
        return Err(range_error("Invalid string length"));
    }
    Ok(())
}

fn require_data(name: &str, index: usize, value: &Value) -> JsResult<Value> {
    if contains_opaque_reference(value) {
        return Err(invalid_data(format!(
            "String.{name} expects argument {} to be a data value.",
            index + 1
        )));
    }
    Ok(value.clone())
}

/// Argument `index` as a string; opaque runtime references reject.
fn str_arg(name: &str, args: &[Value], index: usize) -> JsResult<JsStr> {
    Ok(coerce_to_string(&require_data(
        name,
        index,
        &arg(args, index),
    )?))
}

fn collator_locale(value: Option<&Value>) -> JsResult<CollatorPreferences> {
    let mut prefs = CollatorPreferences::default();
    let Some(value) = value else { return Ok(prefs) };
    let mut tags = Vec::new();
    match value {
        Value::String(s) => tags.push(s.to_rust()),
        Value::Object(array) if array.is_array() => {
            let length = get(array, &PropKey::str("length"))?
                .as_number()
                .unwrap_or(0.0) as usize;
            for i in 0..length.min(4096) {
                match get(array, &PropKey::str(&i.to_string()))? {
                    Value::String(s) => tags.push(s.to_rust()),
                    _ => {
                        return Err(type_error(
                            "String.localeCompare locales must contain only strings.",
                        ));
                    }
                }
            }
        }
        Value::Undefined => return Ok(prefs),
        _ => return Err(type_error("Incorrect locale information provided.")),
    }
    let mut chosen = false;
    for tag in &tags {
        let locale = Locale::try_from_str(tag).map_err(|_| range_error("Invalid language tag"))?;
        if !chosen && crate::stdlib::date::locale_has_cldr_data(&locale) {
            prefs = locale.into();
            chosen = true;
        }
    }
    Ok(prefs)
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Undefined | Value::Null | Value::Bool(false) => false,
        Value::Number(n) => *n != 0.0 && !n.is_nan(),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn well_formed_utf16(units: &[u16]) -> bool {
    let mut i = 0;
    while i < units.len() {
        match units[i] {
            0xD800..=0xDBFF => {
                if !matches!(units.get(i + 1), Some(0xDC00..=0xDFFF)) {
                    return false;
                }
                i += 2;
            }
            0xDC00..=0xDFFF => return false,
            _ => i += 1,
        }
    }
    true
}

fn num_arg(name: &str, args: &[Value], index: usize) -> JsResult<f64> {
    let value = require_data(name, index, &arg(args, index))?;
    if matches!(value, Value::BigInt(_)) {
        return Err(type_error("Cannot convert a BigInt value to a number."));
    }
    Ok(coerce_to_number(&value))
}

fn opt_num(name: &str, args: &[Value], index: usize) -> JsResult<Option<f64>> {
    if arg(args, index).is_undefined() {
        Ok(None)
    } else {
        num_arg(name, args, index).map(Some)
    }
}

fn opt_str(name: &str, args: &[Value], index: usize) -> JsResult<Option<JsStr>> {
    if arg(args, index).is_undefined() {
        Ok(None)
    } else {
        str_arg(name, args, index).map(Some)
    }
}

/// `withPrimitives` whose body may itself suspend.
fn with_prims(
    rt: &Rt,
    site: Site,
    hints: Vec<Hint>,
    values: Vec<Value>,
    body: impl FnOnce(Vec<Value>) -> NResult + 'static,
) -> NResult {
    if !needs_conversion(&values) {
        return body(values);
    }
    let rt = rt.clone();
    NResult::future(async move {
        let converted = primitives(&rt, &hints, values, site).await?;
        body(converted).resolve().await
    })
}

fn ready<T: Into<Value>>(result: JsResult<T>) -> NResult {
    match result {
        Ok(v) => NResult::ok(v),
        Err(e) => NResult::err(e),
    }
}

fn units_value(units: Vec<u16>) -> Value {
    Value::String(JsStr::from_units(units))
}

type Op = Rc<dyn Fn(&Rt, Site, JsStr, Vec<Value>) -> NResult>;

/// A prototype method: ToPrimitive in spec order (the receiver as a string, then the arguments the method
/// consumes, one hint per position; the rest pass through as they are), then `op` on the receiver's string.
fn simple(
    name: &'static str,
    length: usize,
    hints: &[Hint],
    op: impl Fn(&Rt, Site, JsStr, Vec<Value>) -> NResult + 'static,
) -> Method {
    let hints: Vec<Hint> = hints.to_vec();
    let op: Op = Rc::new(op);
    method(name, length, move |rt, site, this, args| {
        if this.is_nullish() {
            return NResult::err(type_error(format!(
                "String.prototype.{name} called on null or undefined."
            )));
        }
        let count = hints.len();
        let mut all_hints = Vec::with_capacity(count + 1);
        all_hints.push(Hint::String);
        all_hints.extend_from_slice(&hints);
        let mut values = vec![this];
        values.extend(args.iter().take(count).cloned());
        let rest: Vec<Value> = args.iter().skip(count).cloned().collect();
        let (op, rt2) = (op.clone(), rt.clone());
        with_prims(rt, site, all_hints, values, move |converted| {
            let mut items = converted.into_iter();
            let value = coerce_to_string(&items.next().unwrap_or(Value::Undefined));
            let mut primitives: Vec<Value> = items.collect();
            primitives.extend(rest);
            op(&rt2, site, value, primitives)
        })
    })
}

/// `simple` for a method whose result is computed synchronously.
fn simple_sync(
    name: &'static str,
    length: usize,
    hints: &[Hint],
    op: impl Fn(&JsStr, &[Value]) -> JsResult<Value> + 'static,
) -> Method {
    simple(name, length, hints, move |_, _, value, args| {
        ready(op(&value, &args))
    })
}

// ----- String.raw / fromCharCode / fromCodePoint -----

fn from_code_point(args: &[Value]) -> JsResult<Value> {
    let mut out: Vec<u16> = Vec::with_capacity(args.len());
    for a in args {
        if matches!(a, Value::BigInt(_)) {
            return Err(type_error("Cannot convert a BigInt value to a number."));
        }
        let n = coerce_to_number(a);
        if n.fract() != 0.0 || !n.is_finite() || !(0.0..=1_114_111.0).contains(&n) {
            return Err(range_error(
                "Arguments contain a value that is out of range of code points",
            ));
        }
        let cp = n as u32;
        if cp >= 0x10000 {
            let v = cp - 0x10000;
            out.push(0xD800 + (v >> 10) as u16);
            out.push(0xDC00 + (v & 0x3FF) as u16);
        } else {
            out.push(cp as u16);
        }
    }
    Ok(units_value(out))
}

fn string_raw(rt: &Rt, site: Site, args: Vec<Value>) -> NResult {
    let raw_value = match arg(&args, 0) {
        Value::Object(template) => tri!(get(&template, &PropKey::str("raw"))),
        _ => Value::Undefined,
    };
    let (count, raw) = match &raw_value {
        Value::Object(raw) => {
            let raw_length = tri!(get(raw, &PropKey::str("length")));
            if matches!(raw_length, Value::BigInt(_)) {
                return NResult::err(type_error("Cannot convert a BigInt value to a number."));
            }
            let count = coerce_to_integer(&raw_length).max(0.0);
            (count, Some(raw.clone()))
        }
        // String.raw applies ToObject to its raw template value; boxed string indices are UTF-16 code units.
        Value::String(text) => (text.len() as f64, None),
        _ => {
            return NResult::err(type_error(
                "String.raw expects a template object with a raw array.",
            ));
        }
    };
    tri!(check_array_length(count));
    let count = count as usize;
    // Each literal is followed by its substitution, except the last literal, or when substitutions run out.
    let mut parts: Vec<Value> = Vec::new();
    for index in 0..count {
        let part = match (&raw_value, &raw) {
            (Value::String(text), None) => Value::String(text.slice(index, index + 1)),
            (_, Some(raw)) => tri!(get(raw, &PropKey::Str(index_key(index)))),
            _ => unreachable!(),
        };
        parts.push(part);
        if index + 1 < count && index + 1 < args.len() {
            parts.push(args[index + 1].clone());
        }
    }
    let rt = rt.clone();
    NResult::future(async move {
        let mut out: Vec<u16> = Vec::new();
        for part in parts {
            out.extend_from_slice(to_primitive_string(&rt, &part, site).await?.units());
        }
        check_length(out.len() as f64)?;
        Ok(units_value(out))
    })
}

// ----- the String global -----

pub fn string_global(rt: &Rt) -> Value {
    let b = &rt.builtins;
    let string = constructor(
        &b.function,
        &b.string,
        "String",
        1,
        NativeFn {
            call: Rc::new(|rt, site, _, args| {
                crate::stdlib::value::coerce(rt, site, "String", args)
            }),
            construct: None,
            callback: true,
        },
    );
    methods(
        &b.function,
        &string,
        vec![
            method("fromCharCode", 1, |_, _, _, args| {
                if args.iter().any(|a| matches!(a, Value::BigInt(_))) {
                    return NResult::err(type_error("Cannot convert a BigInt value to a number."));
                }
                let units: Vec<u16> = args
                    .iter()
                    .map(|a| to_uint32(coerce_to_number(a)) as u16)
                    .collect();
                NResult::ok(units_value(units))
            }),
            method("fromCodePoint", 1, |_, _, _, args| {
                ready(from_code_point(&args))
            }),
            method("raw", 1, |rt, site, _, args| string_raw(rt, site, args)),
        ],
    );

    use Hint::{Number as N, String as S};
    methods(
        &b.function,
        &b.string,
        vec![
            simple_sync("toString", 0, &[], |v, _| Ok(Value::String(v.clone()))),
            simple_sync("valueOf", 0, &[], |v, _| Ok(Value::String(v.clone()))),
            simple_sync("toLowerCase", 0, &[], |v, _| {
                Ok(units_value(to_lower(v.units())))
            }),
            simple_sync("toUpperCase", 0, &[], |v, _| {
                Ok(units_value(to_upper(v.units())))
            }),
            simple_sync("toLocaleLowerCase", 0, &[], |v, _| {
                Ok(units_value(to_lower(v.units())))
            }),
            simple_sync("toLocaleUpperCase", 0, &[], |v, _| {
                Ok(units_value(to_upper(v.units())))
            }),
            simple_sync("trim", 0, &[], |v, _| {
                Ok(Value::String(JsStr::from_slice(trim_units(v.units()))))
            }),
            simple_sync("trimStart", 0, &[], |v, _| {
                Ok(Value::String(JsStr::from_slice(trim_start(v.units()))))
            }),
            simple_sync("trimLeft", 0, &[], |v, _| {
                Ok(Value::String(JsStr::from_slice(trim_start(v.units()))))
            }),
            simple_sync("trimEnd", 0, &[], |v, _| {
                Ok(Value::String(JsStr::from_slice(trim_end(v.units()))))
            }),
            simple_sync("trimRight", 0, &[], |v, _| {
                Ok(Value::String(JsStr::from_slice(trim_end(v.units()))))
            }),
            simple("localeCompare", 3, &[S], |_, _, v, args| {
                let result = (|| -> JsResult<Value> {
                    let that = str_arg("localeCompare", &args, 0)?;
                    let mut prefs = collator_locale(args.get(1))?;
                    let mut options = CollatorOptions::default();
                    if let Some(Value::Object(obj)) = args.get(2) {
                        let read = |key: &str| get(obj, &PropKey::str(key));
                        let sensitivity = read("sensitivity")?;
                        if !matches!(sensitivity, Value::Undefined) {
                            let sensitivity = coerce_to_string(&sensitivity).to_rust();
                            options.strength = Some(match sensitivity.as_str() {
                                "base" => Strength::Primary,
                                "accent" => Strength::Secondary,
                                "case" => Strength::Primary,
                                "variant" => Strength::Tertiary,
                                _ => return Err(range_error("Invalid collation sensitivity")),
                            });
                            if sensitivity == "case" {
                                options.case_level = Some(CaseLevel::On);
                            }
                        }
                        let case_first = read("caseFirst")?;
                        if !matches!(case_first, Value::Undefined) {
                            match coerce_to_string(&case_first).to_rust().as_str() {
                                "upper" => prefs.case_first = Some(CollationCaseFirst::Upper),
                                "lower" => prefs.case_first = Some(CollationCaseFirst::Lower),
                                "false" => prefs.case_first = Some(CollationCaseFirst::False),
                                _ => return Err(range_error("Invalid collation caseFirst option")),
                            }
                        }
                        let numeric = read("numeric")?;
                        if !matches!(numeric, Value::Undefined) {
                            prefs.numeric_ordering = Some(if truthy(&numeric) {
                                CollationNumericOrdering::True
                            } else {
                                CollationNumericOrdering::False
                            });
                        }
                        let ignore = read("ignorePunctuation")?;
                        if !matches!(ignore, Value::Undefined) {
                            options.alternate_handling = Some(if truthy(&ignore) {
                                AlternateHandling::Shifted
                            } else {
                                AlternateHandling::NonIgnorable
                            });
                        }
                    }
                    let result = if let (true, Ok(collator)) = (
                        well_formed_utf16(v.units()) && well_formed_utf16(that.units()),
                        Collator::try_new(prefs, options),
                    ) {
                        let left = String::from_utf16_lossy(v.units());
                        let right = String::from_utf16_lossy(that.units());
                        match collator.compare(&left, &right) {
                            std::cmp::Ordering::Less => -1.0,
                            std::cmp::Ordering::Equal => 0.0,
                            std::cmp::Ordering::Greater => 1.0,
                        }
                    } else {
                        locale_compare(v.units(), that.units())
                    };
                    Ok(Value::Number(result))
                })();
                ready(result)
            }),
            simple_sync("normalize", 0, &[S], |v, args| {
                let form = opt_str("normalize", args, 0)?;
                let name = form
                    .as_ref()
                    .map(|f| f.to_rust())
                    .unwrap_or_else(|| "NFC".into());
                if !matches!(name.as_str(), "NFC" | "NFD" | "NFKC" | "NFKD")
                    || form
                        .as_ref()
                        .is_some_and(|f| f.units().iter().any(|&u| u > 0x7F))
                {
                    let mut shown = String::new();
                    quote_units(form.as_ref().map(|f| f.units()).unwrap_or(&[]), &mut shown);
                    return Err(range_error(format!(
                        "String.normalize expects the form \"NFC\", \"NFD\", \"NFKC\", or \"NFKD\" (got {shown})."
                    )));
                }
                Ok(units_value(normalize(v.units(), &name)))
            }),
            split_method(),
            simple_sync("slice", 2, &[N, N], |v, args| {
                let len = v.len();
                let start = relative(
                    to_integer_or_infinity(opt_num("slice", args, 0)?.unwrap_or(0.0)),
                    len,
                );
                let end = match opt_num("slice", args, 1)? {
                    None => len,
                    Some(n) => relative(to_integer_or_infinity(n), len),
                };
                Ok(Value::String(if start < end {
                    v.slice(start, end)
                } else {
                    JsStr::empty()
                }))
            }),
            searching("includes", includes),
            searching("startsWith", starts_with),
            searching("endsWith", ends_with),
            simple_sync("indexOf", 1, &[S, N], |v, args| {
                let search = str_arg("indexOf", args, 0)?;
                let start = clamp(opt_num("indexOf", args, 1)?.unwrap_or(0.0), v.len());
                Ok(Value::Number(
                    index_of(v.units(), search.units(), start).map_or(-1.0, |i| i as f64),
                ))
            }),
            simple_sync("lastIndexOf", 1, &[S, N], |v, args| {
                let search = str_arg("lastIndexOf", args, 0)?;
                let position = opt_num("lastIndexOf", args, 1)?;
                Ok(Value::Number(last_index_of(
                    v.units(),
                    search.units(),
                    position,
                )))
            }),
            replace_method("replace"),
            replace_method("replaceAll"),
            simple("match", 1, &[], |rt, site, value, args| {
                let rt2 = rt.clone();
                with_pattern(rt, site, &args, move |p| string_match(&rt2, &value, &p))
            }),
            simple("matchAll", 1, &[], |rt, site, value, args| {
                let rt2 = rt.clone();
                with_pattern(rt, site, &args, move |p| string_match_all(&rt2, &value, &p))
            }),
            simple("search", 1, &[], |rt, site, value, args| {
                with_pattern(rt, site, &args, move |p| {
                    let host = to_host_regex(&p, "search", "")?;
                    Ok(Value::Number(symbol_search(host.data(), &value)))
                })
            }),
            simple_sync("repeat", 1, &[N], |v, args| {
                let count = num_arg("repeat", args, 0)?;
                if !count.is_finite() || count < 0.0 {
                    return Err(range_error(
                        "String.repeat expects a finite non-negative count.",
                    ));
                }
                check_length(v.len() as f64 * count)?;
                Ok(units_value(v.units().repeat(count as usize)))
            }),
            simple_sync("padStart", 1, &[N, S], |v, args| {
                let length = num_arg("padStart", args, 0)?;
                check_length(length)?;
                let filler = opt_str("padStart", args, 1)?;
                Ok(units_value(pad(v.units(), length, filler.as_ref(), true)))
            }),
            simple_sync("padEnd", 1, &[N, S], |v, args| {
                let length = num_arg("padEnd", args, 0)?;
                check_length(length)?;
                let filler = opt_str("padEnd", args, 1)?;
                Ok(units_value(pad(v.units(), length, filler.as_ref(), false)))
            }),
            simple_sync("charAt", 1, &[N], |v, args| {
                let pos = to_integer_or_infinity(opt_num("charAt", args, 0)?.unwrap_or(0.0));
                Ok(Value::String(if pos >= 0.0 && pos < v.len() as f64 {
                    v.slice(pos as usize, pos as usize + 1)
                } else {
                    JsStr::empty()
                }))
            }),
            simple_sync("at", 1, &[N], |v, args| {
                let n = to_integer_or_infinity(opt_num("at", args, 0)?.unwrap_or(0.0));
                let k = if n >= 0.0 { n } else { v.len() as f64 + n };
                Ok(if k < 0.0 || k >= v.len() as f64 {
                    Value::Undefined
                } else {
                    Value::String(v.slice(k as usize, k as usize + 1))
                })
            }),
            simple_sync("substring", 2, &[N, N], |v, args| {
                let len = v.len();
                let start = clamp(opt_num("substring", args, 0)?.unwrap_or(0.0), len);
                let end = match opt_num("substring", args, 1)? {
                    None => len,
                    Some(n) => clamp(n, len),
                };
                Ok(Value::String(v.slice(start.min(end), start.max(end))))
            }),
            simple_sync("substr", 2, &[N, N], |v, args| {
                let start = opt_num("substr", args, 0)?.unwrap_or(0.0);
                let length = opt_num("substr", args, 1)?;
                Ok(Value::String(substr(v, start, length)))
            }),
            simple_sync("isWellFormed", 0, &[], |v, _| {
                Ok(Value::Bool(is_well_formed(v.units())))
            }),
            simple_sync("toWellFormed", 0, &[], |v, _| {
                Ok(units_value(to_well_formed(v.units())))
            }),
            simple_sync("charCodeAt", 1, &[N], |v, args| {
                let pos = to_integer_or_infinity(opt_num("charCodeAt", args, 0)?.unwrap_or(0.0));
                Ok(Value::Number(if pos >= 0.0 && pos < v.len() as f64 {
                    v.units()[pos as usize] as f64
                } else {
                    f64::NAN
                }))
            }),
            simple_sync("codePointAt", 1, &[N], |v, args| {
                let pos = to_integer_or_infinity(opt_num("codePointAt", args, 0)?.unwrap_or(0.0));
                Ok(if pos >= 0.0 && pos < v.len() as f64 {
                    Value::Number(code_point_at(v.units(), pos as usize).0 as f64)
                } else {
                    Value::Undefined
                })
            }),
            simple("concat", 1, &[], |rt, site, value, args| {
                with_prims(rt, site, vec![Hint::String], args, move |parts| {
                    let mut joined: Vec<u16> = value.units().to_vec();
                    for index in 0..parts.len() {
                        joined.extend_from_slice(tri!(str_arg("concat", &parts, index)).units());
                    }
                    tri!(check_length(joined.len() as f64));
                    NResult::ok(units_value(joined))
                })
            }),
        ],
    );
    let iterate = fn_(&b.function, "[Symbol.iterator]", 0, |rt, _, this, _| {
        let value = match &this {
            Value::String(s) => s.clone(),
            Value::Undefined | Value::Null => {
                return NResult::err(type_error(
                    "String.prototype.[Symbol.iterator] called on null or undefined.",
                ));
            }
            other => coerce_to_string(other),
        };
        NResult::ok(iterator_object(
            rt,
            ListCursor::cursor(string_code_points(&value)),
        ))
    });
    define(
        &b.string,
        PropKey::Sym(Sym::Iterator),
        Value::Object(iterate),
        HIDDEN,
    );
    Value::Object(string)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn collation_orders_like_icu_root() {
        let mut words = vec![
            "résumé", "resume", "Resume", "résume", "a b", "ab", "a-b", "a_b", "a.b", "10", "9",
            "1",
        ];
        words.sort_by(|a, b| locale_compare(&u(a), &u(b)).partial_cmp(&0.0).unwrap());
        assert_eq!(
            words,
            [
                "1", "10", "9", "a b", "a_b", "a-b", "a.b", "ab", "resume", "Resume", "résume",
                "résumé"
            ]
        );
        let mut letters = vec![
            "a", "B", "b", "A", "é", "e", "f", "_", "1", " ", "Z", "z", "ä",
        ];
        letters.sort_by(|a, b| locale_compare(&u(a), &u(b)).partial_cmp(&0.0).unwrap());
        assert_eq!(
            letters,
            [
                " ", "_", "1", "a", "A", "ä", "b", "B", "e", "é", "f", "z", "Z"
            ]
        );
    }

    #[test]
    fn split_and_search_helpers() {
        assert_eq!(index_of(&u("abcabc"), &u("c"), 3), Some(5));
        assert_eq!(last_index_of(&u("abcabc"), &u("b"), None), 4.0);
        assert_eq!(last_index_of(&u("abcabc"), &u("b"), Some(3.0)), 1.0);
        assert_eq!(pad(&u("a"), 4.0, None, true), u("   a"));
        assert_eq!(
            pad(&u("a"), 6.0, Some(&JsStr::from("xy")), false),
            u("axyxyx")
        );
    }
}
