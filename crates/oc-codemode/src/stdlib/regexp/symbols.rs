//! The `RegExp.prototype[Symbol.*]` algorithms the String methods run: `match`, `matchAll`, `replace` (with
//! `GetSubstitution`), `search`, and `split`.

use super::matching::{
    RawMatch, advance_index, exec_raw, find_at, groups_object, slice_value, to_length,
};
use super::{Compiled, Flags, RegExpData};
use crate::interp::Rt;
use crate::interp::errors::JsResult;
use crate::object::Obj;
use crate::value::{JsStr, Value};

/// `String.prototype.match`: every match text for a global regex, else the first match.
pub enum MatchOutcome {
    None,
    All(Vec<JsStr>),
    One(RawMatch),
}

pub fn symbol_match(rx: &RegExpData, text: &JsStr) -> MatchOutcome {
    let flags = rx.compiled.flags;
    if !flags.global {
        return match exec_raw(rx, text.units()) {
            Some(m) => MatchOutcome::One(m),
            None => MatchOutcome::None,
        };
    }
    rx.set_last_index(0.0);
    let mut out = Vec::new();
    while let Some(m) = exec_raw(rx, text.units()) {
        out.push(text.slice(m.start, m.end));
        if m.start == m.end {
            let at = to_length(rx.last_index()) as usize;
            rx.set_last_index(advance_index(text.units(), at, flags.full_unicode()) as f64);
        }
    }
    if out.is_empty() {
        MatchOutcome::None
    } else {
        MatchOutcome::All(out)
    }
}

/// The matches `String.prototype.matchAll` iterates: from a copy that starts at the regex's `lastIndex`.
pub fn symbol_match_all(
    rx: &RegExpData,
    text: &JsStr,
    mut each: impl FnMut(&RegExpData, RawMatch) -> JsResult<()>,
) -> JsResult<()> {
    let matcher = rx.copy();
    matcher.set_last_index(to_length(rx.last_index()));
    let unicode = matcher.compiled.flags.full_unicode();
    let global = matcher.compiled.flags.global;
    while let Some(m) = exec_raw(&matcher, text.units()) {
        let empty = m.start == m.end;
        each(&matcher, m)?;
        if !global {
            break;
        }
        if empty {
            let at = to_length(matcher.last_index()) as usize;
            matcher.set_last_index(advance_index(text.units(), at, unicode) as f64);
        }
    }
    Ok(())
}

/// The matches `String.prototype.replace` substitutes: one, or all for a global regex. A non-global regex searches
/// from the start and leaves `lastIndex` alone, except that a sticky one matches at `lastIndex` and updates it, as
/// RegExpBuiltinExec does (JavaScriptCore in Bun 1.4.4 agrees).
pub fn replace_matches(rx: &RegExpData, text: &JsStr) -> Vec<RawMatch> {
    let flags = rx.compiled.flags;
    if !flags.global {
        if flags.sticky {
            return exec_raw(rx, text.units()).into_iter().collect();
        }
        return find_at(&rx.compiled, text.units(), 0, false)
            .into_iter()
            .collect();
    }
    rx.set_last_index(0.0);
    let mut out = Vec::new();
    while let Some(m) = exec_raw(rx, text.units()) {
        let empty = m.start == m.end;
        out.push(m);
        if empty {
            let at = to_length(rx.last_index()) as usize;
            rx.set_last_index(advance_index(text.units(), at, flags.full_unicode()) as f64);
        }
    }
    out
}

/// The capture texts of a match (`undefined` for groups that did not participate).
pub fn capture_values(text: &JsStr, m: &RawMatch) -> Vec<Value> {
    m.captures.iter().map(|r| slice_value(text, *r)).collect()
}

/// The `groups` object passed to replacer functions, when the regex has named groups.
pub fn replacer_groups(rt: &Rt, rx: &RegExpData, text: &JsStr, m: &RawMatch) -> Option<Obj> {
    let c = &rx.compiled;
    if !c.has_named_groups() {
        return None;
    }
    Some(groups_object(rt, c, text, m, &|r| slice_value(text, r)))
}

/// Named capture texts for GetSubstitution's `$<name>`: `None` when the regex has no named groups.
fn named_captures(
    c: &Compiled,
    text: &JsStr,
    m: &RawMatch,
) -> Option<Vec<(String, Option<JsStr>)>> {
    if !c.has_named_groups() {
        return None;
    }
    let mut out = Vec::new();
    for name in c.unique_names() {
        let range = c
            .names
            .iter()
            .enumerate()
            .filter(|(_, n)| n.as_deref() == Some(name))
            .find_map(|(i, _)| m.captures.get(i).cloned().flatten());
        out.push((name.to_string(), range.map(|(s, e)| text.slice(s, e))));
    }
    Some(out)
}

/// GetSubstitution: expands `$$ $& $\` $' $n $nn $<name>` in `template`.
pub fn get_substitution(
    matched: &[u16],
    text: &[u16],
    position: usize,
    captures: &[Option<JsStr>],
    named: Option<&[(String, Option<JsStr>)]>,
    template: &[u16],
    out: &mut Vec<u16>,
) {
    let dollar = b'$' as u16;
    let digit = |u: u16| (b'0' as u16..=b'9' as u16).contains(&u);
    let mut i = 0;
    while i < template.len() {
        let c = template[i];
        if c != dollar || i + 1 >= template.len() {
            out.push(c);
            i += 1;
            continue;
        }
        let next = template[i + 1];
        match next {
            0x24 => {
                out.push(dollar);
                i += 2;
            }
            0x26 => {
                out.extend_from_slice(matched);
                i += 2;
            }
            0x60 => {
                out.extend_from_slice(&text[..position.min(text.len())]);
                i += 2;
            }
            0x27 => {
                let tail = position + matched.len();
                if tail < text.len() {
                    out.extend_from_slice(&text[tail..]);
                }
                i += 2;
            }
            n if digit(n) => {
                let count = captures.len();
                let two = i + 2 < template.len() && digit(template[i + 2]);
                let mut digits = if two { 2 } else { 1 };
                let mut index = (n - b'0' as u16) as usize;
                if two {
                    index = index * 10 + (template[i + 2] - b'0' as u16) as usize;
                    if index > count {
                        digits = 1;
                        index = (n - b'0' as u16) as usize;
                    }
                }
                if index >= 1 && index <= count {
                    if let Some(s) = &captures[index - 1] {
                        out.extend_from_slice(s.units());
                    }
                } else {
                    out.extend_from_slice(&template[i..i + 1 + digits]);
                }
                i += 1 + digits;
            }
            0x3C => {
                let close = template[i + 2..].iter().position(|&u| u == b'>' as u16);
                match (close, named) {
                    (Some(rel), Some(named)) => {
                        let name = String::from_utf16_lossy(&template[i + 2..i + 2 + rel]);
                        if let Some((_, Some(s))) = named.iter().find(|(n, _)| *n == name) {
                            out.extend_from_slice(s.units());
                        }
                        i += 2 + rel + 1;
                    }
                    _ => {
                        out.extend_from_slice(&template[i..i + 2]);
                        i += 2;
                    }
                }
            }
            _ => {
                out.push(dollar);
                i += 1;
            }
        }
    }
}

/// `string.replace(regex, template)` / `replaceAll` with a substitution template.
pub fn replace_with_template(rx: &RegExpData, text: &JsStr, template: &JsStr) -> JsStr {
    let matches = replace_matches(rx, text);
    let units = text.units();
    let mut out: Vec<u16> = Vec::with_capacity(units.len());
    let mut next = 0usize;
    for m in &matches {
        let position = m.start.min(units.len());
        let captures: Vec<Option<JsStr>> = m
            .captures
            .iter()
            .map(|r| r.map(|(s, e)| text.slice(s, e)))
            .collect();
        let named = named_captures(&rx.compiled, text, m);
        let mut replacement = Vec::new();
        get_substitution(
            &units[m.start..m.end],
            units,
            position,
            &captures,
            named.as_deref(),
            template.units(),
            &mut replacement,
        );
        if position >= next {
            out.extend_from_slice(&units[next..position]);
            out.extend_from_slice(&replacement);
            next = position + (m.end - m.start);
        }
    }
    if next < units.len() {
        out.extend_from_slice(&units[next..]);
    }
    JsStr::from_units(out)
}

/// `String.prototype.search`: the index of the first match from 0, leaving `lastIndex` as it was.
pub fn symbol_search(rx: &RegExpData, text: &JsStr) -> f64 {
    let previous = rx.last_index();
    rx.set_last_index(0.0);
    let result = exec_raw(rx, text.units());
    rx.set_last_index(previous);
    match result {
        Some(m) => m.start as f64,
        None => -1.0,
    }
}

/// `String.prototype.split` with a RegExp separator, on a sticky copy so the original's `lastIndex` is untouched.
pub fn symbol_split(rx: &RegExpData, text: &JsStr, limit: Option<f64>) -> Vec<Value> {
    let lim = match limit {
        None => u32::MAX,
        Some(n) => crate::number::to_uint32(n),
    };
    let mut out: Vec<Value> = Vec::new();
    if lim == 0 {
        return out;
    }
    let splitter = rx.with_flags(Flags {
        sticky: true,
        ..rx.compiled.flags
    });
    let c = &splitter.compiled;
    let units = text.units();
    let size = units.len();
    let unicode = c.flags.full_unicode();
    if size == 0 {
        if find_at(c, units, 0, true).is_none() {
            out.push(Value::String(text.clone()));
        }
        return out;
    }
    let mut p = 0usize;
    let mut q = p;
    while q < size {
        // The next position at or after q where the sticky splitter matches.
        let Some(m) = find_at(c, units, q, false) else {
            break;
        };
        if m.start >= size {
            break;
        }
        let e = m.end.min(size);
        if e == p {
            q = advance_index(units, m.start, unicode);
            continue;
        }
        out.push(Value::String(text.slice(p, m.start)));
        // Past the array limit the caller fails anyway; do not build more than that.
        if out.len() as u32 == lim || out.len() > crate::interp::limits::MAX_ARRAY_LENGTH {
            return out;
        }
        p = e;
        for r in &m.captures {
            out.push(slice_value(text, *r));
            if out.len() as u32 == lim {
                return out;
            }
        }
        q = p;
    }
    out.push(Value::String(text.slice(p, size)));
    out
}
