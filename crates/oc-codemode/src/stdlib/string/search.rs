//! `includes`, `startsWith`, `endsWith`, `lastIndexOf`, and `substr` over UTF-16 code units.

use super::units::{clamp, index_of};
use super::{opt_num, simple, str_arg, with_prims};
use crate::interp::coerce::Hint;
use crate::interp::errors::type_error;
use crate::interp::function::{Method, NResult, arg};
use crate::number::to_integer_or_infinity;
use crate::stdlib::regexp::as_regexp;
use crate::value::{JsStr, Value};

/// `includes`, `startsWith`, and `endsWith` reject a RegExp before converting their search string and position.
pub(super) fn searching(name: &'static str, op: fn(&[u16], &[u16], Option<f64>) -> bool) -> Method {
    simple(name, 1, &[], move |rt, site, value, args| {
        if as_regexp(&arg(&args, 0)).is_some() {
            return NResult::err(type_error(format!(
                "String.{name} cannot take a regular expression; use regex.test(string) or String.search instead."
            )));
        }
        let values: Vec<Value> = args.iter().take(2).cloned().collect();
        with_prims(
            rt,
            site,
            vec![Hint::String, Hint::Number],
            values,
            move |p| {
                let search = tri!(str_arg(name, &p, 0));
                let position = tri!(opt_num(name, &p, 1));
                NResult::ok(op(value.units(), search.units(), position))
            },
        )
    })
}

pub(super) fn includes(value: &[u16], search: &[u16], position: Option<f64>) -> bool {
    let start = clamp(position.unwrap_or(0.0), value.len());
    index_of(value, search, start).is_some()
}

pub(super) fn starts_with(value: &[u16], search: &[u16], position: Option<f64>) -> bool {
    let start = clamp(position.unwrap_or(0.0), value.len());
    start + search.len() <= value.len() && &value[start..start + search.len()] == search
}

pub(super) fn ends_with(value: &[u16], search: &[u16], position: Option<f64>) -> bool {
    let end = match position {
        None => value.len(),
        Some(p) => clamp(p, value.len()),
    };
    end >= search.len() && &value[end - search.len()..end] == search
}

pub(super) fn last_index_of(value: &[u16], search: &[u16], position: Option<f64>) -> f64 {
    let pos = match position {
        Some(n) if !n.is_nan() => to_integer_or_infinity(n),
        _ => f64::INFINITY,
    };
    let len = value.len();
    if search.len() > len {
        return -1.0;
    }
    let start = (pos.max(0.0).min(len as f64) as usize).min(len - search.len());
    (0..=start)
        .rev()
        .find(|&i| &value[i..i + search.len()] == search)
        .map_or(-1.0, |i| i as f64)
}

pub(super) fn substr(value: &JsStr, start: f64, length: Option<f64>) -> JsStr {
    let size = value.len() as f64;
    let start = to_integer_or_infinity(start);
    let start = if start == f64::NEG_INFINITY {
        0.0
    } else if start < 0.0 {
        (size + start).max(0.0)
    } else {
        start.min(size)
    };
    let length = match length {
        None => size,
        Some(n) => to_integer_or_infinity(n),
    };
    let end = (start + length).min(size);
    if start >= end {
        JsStr::empty()
    } else {
        value.slice(start as usize, end as usize)
    }
}
