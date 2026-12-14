//! Matching: `lastIndex` stepping, raw matches at an index, and the `exec` result object.

use super::{Compiled, RegExpData};
use crate::interp::Rt;
use crate::object::{Obj, define_data};
use crate::value::{JsStr, Value};

/// One match: the matched range and each capture's range (`None` when the group did not participate).
#[derive(Clone, Debug)]
pub struct RawMatch {
    pub start: usize,
    pub end: usize,
    pub captures: Vec<Option<(usize, usize)>>,
}

/// ToLength.
pub fn to_length(n: f64) -> f64 {
    if n.is_nan() || n <= 0.0 {
        return 0.0;
    }
    n.floor().min(9_007_199_254_740_991.0)
}

/// AdvanceStringIndex.
pub fn advance_index(text: &[u16], index: usize, unicode: bool) -> usize {
    if !unicode || index + 1 >= text.len() {
        return index + 1;
    }
    let (a, b) = (text[index], text[index + 1]);
    if (0xD800..0xDC00).contains(&a) && (0xDC00..0xE000).contains(&b) {
        index + 2
    } else {
        index + 1
    }
}

/// The first match starting at or after `start` (exactly at `start` when `sticky`).
pub(super) fn find_at(c: &Compiled, text: &[u16], start: usize, sticky: bool) -> Option<RawMatch> {
    if start > text.len() {
        return None;
    }
    let search = |from: usize| {
        let m = if c.flags.full_unicode() {
            c.regex.find_from_utf16(text, from).next()
        } else {
            c.regex.find_from_ucs2(text, from).next()
        }?;
        Some(RawMatch {
            start: m.range.start,
            end: m.range.end,
            captures: m
                .captures
                .iter()
                .map(|r| r.as_ref().map(|r| (r.start, r.end)))
                .collect(),
        })
    };
    // Like JSC, a Unicode-mode search that starts inside a surrogate pair matches nothing but an empty match there,
    // then continues after the pair.
    let mid_pair = c.flags.full_unicode()
        && start > 0
        && start < text.len()
        && (0xDC00..0xE000).contains(&text[start])
        && (0xD800..0xDC00).contains(&text[start - 1]);
    if mid_pair {
        if let Some(m) = search(start)
            && m.start == start
            && m.end == start
        {
            return Some(m);
        }
        if sticky {
            return None;
        }
        return search(start + 1);
    }
    if sticky && let Some(probe) = c.probe() {
        // The pattern cannot match empty, so a match at `start` begins with the character there.
        if start >= text.len() {
            return None;
        }
        let pair = c.flags.full_unicode()
            && start + 1 < text.len()
            && (0xD800..0xDC00).contains(&text[start])
            && (0xDC00..0xE000).contains(&text[start + 1]);
        let unit = &text[start..start + if pair { 2 } else { 1 }];
        let hit = if c.flags.full_unicode() {
            probe.find_from_utf16(unit, 0).next().is_some()
        } else {
            probe.find_from_ucs2(unit, 0).next().is_some()
        };
        if !hit {
            return None;
        }
    }
    if sticky && let Some(anchored) = c.anchored() {
        let rest = &text[start..];
        let m = if c.flags.full_unicode() {
            anchored.find_from_utf16(rest, 0).next()
        } else {
            anchored.find_from_ucs2(rest, 0).next()
        }?;
        if m.range.start != 0 {
            return None;
        }
        return Some(RawMatch {
            start: start + m.range.start,
            end: start + m.range.end,
            captures: m
                .captures
                .iter()
                .map(|r| r.as_ref().map(|r| (start + r.start, start + r.end)))
                .collect(),
        });
    }
    let m = search(start)?;
    if sticky && m.start != start {
        return None;
    }
    Some(m)
}

/// RegExpBuiltinExec: reads and updates `lastIndex` for global and sticky regexes.
pub fn exec_raw(rx: &RegExpData, text: &[u16]) -> Option<RawMatch> {
    let flags = rx.compiled.flags;
    let stateful = flags.global || flags.sticky;
    let mut last_index = to_length(rx.last_index());
    if !stateful {
        last_index = 0.0;
    }
    if last_index > text.len() as f64 {
        if stateful {
            rx.set_last_index(0.0);
        }
        return None;
    }
    let mut start = last_index as usize;
    // A Unicode-mode regex never starts inside a surrogate pair: JavaScriptCore (Bun 1.4.4) and V8 move back to the
    // pair's lead surrogate.
    if flags.full_unicode()
        && start > 0
        && start < text.len()
        && (0xDC00..0xE000).contains(&text[start])
        && (0xD800..0xDC00).contains(&text[start - 1])
    {
        start -= 1;
    }
    match find_at(&rx.compiled, text, start, flags.sticky) {
        None => {
            if stateful {
                rx.set_last_index(0.0);
            }
            None
        }
        Some(m) => {
            if stateful {
                rx.set_last_index(m.end as f64);
            }
            Some(m)
        }
    }
}

pub(super) fn slice_value(text: &JsStr, range: Option<(usize, usize)>) -> Value {
    match range {
        Some((s, e)) => Value::String(text.slice(s, e)),
        None => Value::Undefined,
    }
}

/// The `groups` object of a match (named groups only), keyed in first-appearance order.
pub(super) fn groups_object(
    rt: &Rt,
    c: &Compiled,
    text: &JsStr,
    m: &RawMatch,
    range_value: &dyn Fn(Option<(usize, usize)>) -> Value,
) -> Obj {
    let groups = Obj::ordinary(&rt.builtins.object);
    for name in c.unique_names() {
        let range = c
            .names
            .iter()
            .enumerate()
            .filter(|(_, n)| n.as_deref() == Some(name))
            .find_map(|(i, _)| m.captures.get(i).cloned().flatten());
        let _ = text;
        define_data(&groups, name, range_value(range));
    }
    groups
}

/// The array `exec` and `match` return: captures plus `index`, `input`, `groups`, and
/// `indices` (`d` flag).
pub fn match_to_value(rt: &Rt, rx: &RegExpData, text: &JsStr, m: &RawMatch) -> Obj {
    let c = &rx.compiled;
    let mut items = vec![Value::String(text.slice(m.start, m.end))];
    items.extend(m.captures.iter().map(|r| slice_value(text, *r)));
    let result = Obj::array(&rt.builtins.array, items);
    define_data(&result, "index", Value::Number(m.start as f64));
    define_data(&result, "input", Value::String(text.clone()));
    let groups = if c.has_named_groups() {
        Value::Object(groups_object(rt, c, text, m, &|r| slice_value(text, r)))
    } else {
        Value::Undefined
    };
    define_data(&result, "groups", groups);
    if c.flags.has_indices {
        let pair = |r: Option<(usize, usize)>| match r {
            Some((s, e)) => Value::Object(Obj::array(
                &rt.builtins.array,
                vec![Value::Number(s as f64), Value::Number(e as f64)],
            )),
            None => Value::Undefined,
        };
        let mut ranges = vec![pair(Some((m.start, m.end)))];
        ranges.extend(m.captures.iter().map(|r| pair(*r)));
        let indices = Obj::array(&rt.builtins.array, ranges);
        let groups = if c.has_named_groups() {
            Value::Object(groups_object(rt, c, text, m, &pair))
        } else {
            Value::Undefined
        };
        define_data(&indices, "groups", groups);
        define_data(&result, "indices", Value::Object(indices));
    }
    result
}
