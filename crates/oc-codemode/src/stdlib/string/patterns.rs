//! The regular-expression halves of `String.prototype`: `match`, `matchAll`, `replace`/`replaceAll`, and `split`.

use super::units::{replace_string_template, split_string, string_positions};
use super::{num_arg, ready, require_data, simple, str_arg, units_value, with_prims};
use crate::interp::callback::{apply_collection_callback, is_supported_callback};
use crate::interp::coerce::{Hint, coerce_to_string, to_primitive_string};
use crate::interp::errors::{JsResult, type_error};
use crate::interp::function::{Method, NResult, arg};
use crate::interp::iteration::{ListCursor, iterator_object};
use crate::interp::limits::check_array_length;
use crate::interp::{Rt, Site};
use crate::number::to_uint32;
use crate::object::Obj;
use crate::stdlib::regexp::{
    MatchOutcome, RegExpData, as_regexp, capture_values, match_to_value, replace_matches,
    replace_with_template, replacer_groups, symbol_match, symbol_match_all, symbol_split,
    to_host_regex,
};
use crate::value::{JsStr, Value};

fn replace_all_needs_global(rx: &RegExpData) -> JsResult<()> {
    if !rx.flag_set().global {
        return Err(type_error(format!(
            "String.replaceAll requires a regular expression with the global (g) flag: write /{}/{}g, or use String.replace to replace only the first match.",
            rx.source, rx.flags
        )));
    }
    Ok(())
}

/// `withPattern`: a RegExp is read as is; anything else converts to its pattern text.
pub(super) fn with_pattern(
    rt: &Rt,
    site: Site,
    args: &[Value],
    op: impl FnOnce(Value) -> JsResult<Value> + 'static,
) -> NResult {
    let first = arg(args, 0);
    if as_regexp(&first).is_some() {
        return ready(op(first));
    }
    with_prims(rt, site, vec![Hint::String], vec![first], move |p| {
        ready(op(p.into_iter().next().unwrap_or_default()))
    })
}

pub(super) fn string_match(rt: &Rt, value: &JsStr, pattern: &Value) -> JsResult<Value> {
    let host = to_host_regex(pattern, "match", "")?;
    let rx = host.data();
    Ok(match symbol_match(rx, value) {
        MatchOutcome::None => Value::Null,
        MatchOutcome::All(list) => Value::Object(Obj::array(
            &rt.builtins.array,
            list.into_iter().map(Value::String).collect(),
        )),
        MatchOutcome::One(m) => Value::Object(match_to_value(rt, rx, value, &m)),
    })
}

pub(super) fn string_match_all(rt: &Rt, value: &JsStr, pattern: &Value) -> JsResult<Value> {
    let host = to_host_regex(pattern, "matchAll", "g")?;
    let rx = host.data();
    if !rx.flag_set().global {
        return Err(type_error(format!(
            "String.matchAll requires a regular expression with the global (g) flag: write /{}/{}g, or use String.match for a single match.",
            rx.source, rx.flags
        )));
    }
    let mut matches: Vec<Value> = Vec::new();
    symbol_match_all(rx, value, |matcher, m| {
        check_array_length((matches.len() + 1) as f64)?;
        matches.push(Value::Object(match_to_value(rt, matcher, value, &m)));
        Ok(())
    })?;
    // `String.prototype.matchAll` returns a RegExp String Iterator, not an array. Iterator helpers such as
    // `.map()` therefore produce another iterator object, as in the host runtime.
    Ok(iterator_object(rt, ListCursor::cursor(matches)))
}

/// One match a replacer function is called for.
struct Replacement {
    offset: usize,
    length: usize,
    args: Vec<Value>,
}

fn replace_with_callback(
    rt: &Rt,
    site: Site,
    value: JsStr,
    name: &'static str,
    pattern: Value,
    replacer: Value,
) -> NResult {
    let apply = tri!(apply_collection_callback(
        &replacer,
        &format!("String.{name}")
    ));
    let mut found: Vec<Replacement> = Vec::new();
    if let Some(rx) = as_regexp(&pattern) {
        if name == "replaceAll" {
            tri!(replace_all_needs_global(rx));
        }
        for m in replace_matches(rx, &value) {
            let mut args = vec![Value::String(value.slice(m.start, m.end))];
            args.extend(capture_values(&value, &m));
            args.push(Value::Number(m.start as f64));
            args.push(Value::String(value.clone()));
            if let Some(groups) = replacer_groups(rt, rx, &value, &m) {
                args.push(Value::Object(groups));
            }
            found.push(Replacement {
                offset: m.start,
                length: m.end - m.start,
                args,
            });
        }
    } else {
        let search = tri!(require_data(name, 0, &pattern).map(|p| coerce_to_string(&p)));
        for p in string_positions(value.units(), search.units(), name == "replaceAll") {
            found.push(Replacement {
                offset: p,
                length: search.len(),
                args: vec![
                    Value::String(search.clone()),
                    Value::Number(p as f64),
                    Value::String(value.clone()),
                ],
            });
        }
    }
    let rt = rt.clone();
    NResult::future(async move {
        let units = value.units();
        let mut out: Vec<u16> = Vec::with_capacity(units.len());
        let mut end = 0usize;
        for r in found {
            let replacement = apply(&rt, r.args, Value::Undefined, site).await?;
            if r.offset > end {
                out.extend_from_slice(&units[end..r.offset]);
            }
            // `String(result)`, as upstream 2.3.0's program-code replace reads it: an object's toString runs.
            out.extend_from_slice(to_primitive_string(&rt, &replacement, site).await?.units());
            end = r.offset + r.length;
        }
        if end < units.len() {
            out.extend_from_slice(&units[end..]);
        }
        Ok(units_value(out))
    })
}

pub(super) fn replace_method(name: &'static str) -> Method {
    simple(name, 2, &[], move |rt, site, value, args| {
        let pattern = arg(&args, 0);
        let replacer = arg(&args, 1);
        let is_regexp = as_regexp(&pattern).is_some();
        let callback = is_supported_callback(&replacer);
        // A RegExp pattern is used as is; a plain one converts to its search string, then a non-callable
        // replacement.
        let values = vec![
            if is_regexp {
                Value::Undefined
            } else {
                pattern.clone()
            },
            if callback {
                Value::Undefined
            } else {
                replacer.clone()
            },
        ];
        let rt2 = rt.clone();
        with_prims(rt, site, vec![Hint::String], values, move |primitives| {
            if callback {
                let target = if is_regexp {
                    pattern
                } else {
                    arg(&primitives, 0)
                };
                return replace_with_callback(&rt2, site, value, name, target, replacer);
            }
            if replacer.js_typeof() == "function" {
                return NResult::err(type_error(format!(
                    "String.{name} cannot use this callable as a replacer; wrap it in an arrow function, e.g. (match) => fn(match)."
                )));
            }
            if let Some(rx) = as_regexp(&pattern) {
                let text = tri!(str_arg(name, &primitives, 1));
                if name == "replaceAll" {
                    tri!(replace_all_needs_global(rx));
                }
                return NResult::ok(replace_with_template(rx, &value, &text));
            }
            let search = tri!(str_arg(name, &primitives, 0));
            let template = tri!(str_arg(name, &primitives, 1));
            NResult::ok(replace_string_template(
                &value,
                &search,
                &template,
                name == "replaceAll",
            ))
        })
    })
}

pub(super) fn split_method() -> Method {
    simple("split", 2, &[], |rt, site, value, args| {
        let separator = arg(&args, 0);
        let limit_arg = arg(&args, 1);
        let is_regexp = as_regexp(&separator).is_some();
        // A RegExp separator is used as is; the limit converts before a plain separator does, as in the spec.
        let values = vec![
            limit_arg.clone(),
            if is_regexp {
                Value::Undefined
            } else {
                separator.clone()
            },
        ];
        let rt2 = rt.clone();
        with_prims(
            rt,
            site,
            vec![Hint::Number, Hint::String],
            values,
            move |primitives| {
                let wrap = |parts: Vec<Value>| -> NResult {
                    tri!(check_array_length(parts.len() as f64));
                    NResult::ok(Value::Object(Obj::array(&rt2.builtins.array, parts)))
                };
                let pattern = arg(&primitives, 1);
                let requested = if limit_arg.is_undefined() {
                    None
                } else {
                    Some(tri!(num_arg(
                        "split",
                        &[pattern.clone(), arg(&primitives, 0)],
                        1
                    )))
                };
                // Native: an undefined separator returns the whole string, not a split on "undefined", unless the
                // limit truncates to zero.
                if separator.is_undefined() {
                    return wrap(if requested.is_some_and(|n| to_uint32(n) == 0) {
                        vec![]
                    } else {
                        vec![Value::String(value)]
                    });
                }
                if let Some(rx) = as_regexp(&separator) {
                    return wrap(symbol_split(rx, &value, requested));
                }
                let sep = tri!(str_arg("split", &[pattern], 0));
                wrap(split_string(
                    &value,
                    &sep,
                    requested.map(to_uint32).unwrap_or(u32::MAX),
                ))
            },
        )
    })
}
