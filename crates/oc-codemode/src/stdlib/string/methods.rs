//! `String.prototype` accessor/comparison methods (`string.ts` prototype
//! registrations; extracted from `string.rs`, used by `string_global`).

use icu_collator::{
    Collator,
    options::{AlternateHandling, CaseLevel, CollatorOptions, Strength},
    preferences::{CollationCaseFirst, CollationNumericOrdering},
};

use super::search::last_index_of;
use super::units::{clamp, code_point_at, index_of, normalize, relative};
use super::{
    check_length, collator_locale, locale_compare, num_arg, opt_num, opt_str, str_arg, truthy,
    units_value, well_formed_utf16,
};
use crate::data::quote_units;
use crate::interp::coerce::coerce_to_string;
use crate::interp::errors::{JsResult, range_error};
use crate::number::to_integer_or_infinity;
use crate::object::get;
use crate::value::{JsStr, PropKey, Value};

pub(super) fn string_locale_compare(v: &JsStr, args: &[Value]) -> JsResult<Value> {
    let that = str_arg("localeCompare", args, 0)?;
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
}
pub(super) fn string_normalize(v: &JsStr, args: &[Value]) -> JsResult<Value> {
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
}

pub(super) fn string_slice(v: &JsStr, args: &[Value]) -> JsResult<Value> {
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
}

pub(super) fn string_index_of(v: &JsStr, args: &[Value]) -> JsResult<Value> {
    let search = str_arg("indexOf", args, 0)?;
    let start = clamp(opt_num("indexOf", args, 1)?.unwrap_or(0.0), v.len());
    Ok(Value::Number(
        index_of(v.units(), search.units(), start).map_or(-1.0, |i| i as f64),
    ))
}

pub(super) fn string_last_index_of(v: &JsStr, args: &[Value]) -> JsResult<Value> {
    let search = str_arg("lastIndexOf", args, 0)?;
    let position = opt_num("lastIndexOf", args, 1)?;
    Ok(Value::Number(last_index_of(
        v.units(),
        search.units(),
        position,
    )))
}

pub(super) fn string_repeat(v: &JsStr, args: &[Value]) -> JsResult<Value> {
    let count = num_arg("repeat", args, 0)?;
    if !count.is_finite() || count < 0.0 {
        return Err(range_error(
            "String.repeat expects a finite non-negative count.",
        ));
    }
    check_length(v.len() as f64 * count)?;
    Ok(units_value(v.units().repeat(count as usize)))
}

pub(super) fn string_char_at(v: &JsStr, args: &[Value]) -> JsResult<Value> {
    let pos = to_integer_or_infinity(opt_num("charAt", args, 0)?.unwrap_or(0.0));
    Ok(Value::String(if pos >= 0.0 && pos < v.len() as f64 {
        v.slice(pos as usize, pos as usize + 1)
    } else {
        JsStr::empty()
    }))
}

pub(super) fn string_at(v: &JsStr, args: &[Value]) -> JsResult<Value> {
    let n = to_integer_or_infinity(opt_num("at", args, 0)?.unwrap_or(0.0));
    let k = if n >= 0.0 { n } else { v.len() as f64 + n };
    Ok(if k < 0.0 || k >= v.len() as f64 {
        Value::Undefined
    } else {
        Value::String(v.slice(k as usize, k as usize + 1))
    })
}

pub(super) fn string_substring(v: &JsStr, args: &[Value]) -> JsResult<Value> {
    let len = v.len();
    let start = clamp(opt_num("substring", args, 0)?.unwrap_or(0.0), len);
    let end = match opt_num("substring", args, 1)? {
        None => len,
        Some(n) => clamp(n, len),
    };
    Ok(Value::String(v.slice(start.min(end), start.max(end))))
}

pub(super) fn string_char_code_at(v: &JsStr, args: &[Value]) -> JsResult<Value> {
    let pos = to_integer_or_infinity(opt_num("charCodeAt", args, 0)?.unwrap_or(0.0));
    Ok(Value::Number(if pos >= 0.0 && pos < v.len() as f64 {
        v.units()[pos as usize] as f64
    } else {
        f64::NAN
    }))
}

pub(super) fn string_code_point_at(v: &JsStr, args: &[Value]) -> JsResult<Value> {
    let pos = to_integer_or_infinity(opt_num("codePointAt", args, 0)?.unwrap_or(0.0));
    Ok(if pos >= 0.0 && pos < v.len() as f64 {
        Value::Number(code_point_at(v.units(), pos as usize).0 as f64)
    } else {
        Value::Undefined
    })
}
