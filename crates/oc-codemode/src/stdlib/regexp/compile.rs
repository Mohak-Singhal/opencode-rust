//! Compiling patterns: the compile cache, lookbehind probes, compile errors, pattern escaping, and constructing or
//! cloning RegExp objects.

use std::rc::Rc;

use super::{Compiled, RegExpData, sticky};
use crate::data::quote_units;
use crate::interp::Rt;
use crate::interp::coerce::coerce_to_string;
use crate::interp::errors::{JsResult, syntax_error};
use crate::interp::function::arg;
use crate::object::{Obj, ObjKind};
use crate::value::{JsStr, Value};

type CompileCache = std::collections::HashMap<(Vec<u16>, String), Rc<Compiled>>;

thread_local! {
    /// Compiled patterns by (pattern, flags): regex literals in loops and pattern strings compile once.
    pub(super) static CACHE: std::cell::RefCell<CompileCache> = std::cell::RefCell::new(CompileCache::new());
}

/// Whether matching can depend on the text before the match start: `^`, `\b`, `\B`, or a lookbehind.
fn looks_behind(chars: &[u32]) -> bool {
    let ch = |c: char| c as u32;
    let mut i = 0;
    let mut in_class = false;
    while i < chars.len() {
        let c = chars[i];
        if c == ch('\\') {
            if !in_class && matches!(chars.get(i + 1), Some(&n) if n == ch('b') || n == ch('B')) {
                return true;
            }
            i += 2;
            continue;
        }
        if in_class {
            if c == ch(']') {
                in_class = false;
            } else if c == ch('[') {
                // A nested v-mode class: stay conservative.
                return true;
            }
        } else if c == ch('[') {
            in_class = true;
            if chars.get(i + 1) == Some(&ch('^')) {
                i += 1;
            }
        } else if c == ch('^')
            || (c == ch('(')
                && chars.get(i + 1) == Some(&ch('?'))
                && chars.get(i + 2) == Some(&ch('<'))
                && matches!(chars.get(i + 3), Some(&n) if n == ch('=') || n == ch('!')))
        {
            return true;
        }
        i += 1;
    }
    false
}

impl Compiled {
    pub(super) fn probe(&self) -> Option<&regress::Regex> {
        self.probe
            .get_or_init(|| {
                if self.options.unicode_sets {
                    return None;
                }
                let atoms = sticky::first_atoms(&self.chars, self.options.unicode)?;
                let mut source: Vec<u32> = "^(?:".chars().map(|c| c as u32).collect();
                for (i, atom) in atoms.iter().enumerate() {
                    if i > 0 {
                        source.push('|' as u32);
                    }
                    source.extend_from_slice(atom);
                }
                source.push(')' as u32);
                regress::Regex::from_unicode(source.into_iter(), self.options).ok()
            })
            .as_ref()
    }

    pub(super) fn anchored(&self) -> Option<&regress::Regex> {
        self.anchored
            .get_or_init(|| {
                if self.options.multiline || looks_behind(&self.chars) {
                    return None;
                }
                let mut wrapped: Vec<u32> = "^(?:".chars().map(|c| c as u32).collect();
                wrapped.extend_from_slice(&self.chars);
                wrapped.push(')' as u32);
                regress::Regex::from_unicode(wrapped.into_iter(), self.options).ok()
            })
            .as_ref()
    }
}

/// Why a pattern did not compile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompileError {
    Flags,
    Pattern(String),
}

impl CompileError {
    /// The host engine's reason text (without its "Invalid regular expression: " prefix).
    pub fn reason(&self) -> String {
        match self {
            CompileError::Flags => "Invalid flags supplied to RegExp constructor.".into(),
            CompileError::Pattern(reason) => reason.clone(),
        }
    }
}

/// A pattern the validator accepted but the engine could not compile: closest Yarr text.
pub(super) fn engine_reason(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    if lower.contains("parenthes") {
        "missing )".into()
    } else if lower.contains("quantifier") {
        "nothing to repeat".into()
    } else if lower.contains("bracket") {
        "missing terminating ] for character class".into()
    } else if lower.contains("too deeply nested") {
        "too many nested disjunctions".into()
    } else if lower.contains("limit") {
        "regular expression too large".into()
    } else {
        lower
    }
}

/// JSC's `source` escaping: `/` outside a class and line terminators become escapes; the empty pattern is `(?:)`.
pub fn escape_pattern(pattern: &[u16]) -> JsStr {
    if pattern.is_empty() {
        return JsStr::from("(?:)");
    }
    let mut out: Vec<u16> = Vec::with_capacity(pattern.len());
    let mut backslash = false;
    let mut in_brackets = false;
    for &c in pattern {
        let mut escape = false;
        if !backslash {
            if in_brackets {
                if c == b']' as u16 {
                    in_brackets = false;
                }
            } else if c == b'/' as u16 {
                escape = true;
            } else if c == b'[' as u16 {
                in_brackets = true;
            }
        }
        let terminator = matches!(c, 0x0A | 0x0D | 0x2028 | 0x2029);
        if escape || terminator {
            if !backslash {
                out.push(b'\\' as u16);
            }
            match c {
                0x0A => out.push(b'n' as u16),
                0x0D => out.push(b'r' as u16),
                0x2028 => out.extend("u2028".encode_utf16()),
                0x2029 => out.extend("u2029".encode_utf16()),
                _ => out.push(c),
            }
        } else {
            out.push(c);
        }
        backslash = !backslash && c == b'\\' as u16;
    }
    JsStr::from_units(out)
}

fn quoted(units: &[u16]) -> String {
    let mut out = String::new();
    quote_units(units, &mut out);
    out
}

const ESCAPE_REGEX_HINT: &str = "To match special characters like ( ) [ ] { } + * ? . literally, escape them with a backslash (e.g. \"\\\\(\") or test for them with String.includes instead.";

pub fn regexp_data(o: &Obj) -> Option<&RegExpData> {
    match o.kind() {
        ObjKind::RegExp(r) => Some(r),
        _ => None,
    }
}

pub fn as_regexp(value: &Value) -> Option<&RegExpData> {
    match value {
        Value::Object(o) => regexp_data(o),
        _ => None,
    }
}

/// A RegExp object around `data`.
pub fn regexp_object(proto: &Obj, data: RegExpData) -> Obj {
    Obj::new(Some(proto.clone()), ObjKind::RegExp(data))
}

/// A regex the String methods run: the RegExp object's own (sharing its `lastIndex`) or a fresh one compiled from
/// a pattern string.
pub enum HostRegex {
    Object(Obj),
    Fresh(RegExpData),
}

impl HostRegex {
    pub fn data(&self) -> &RegExpData {
        match self {
            HostRegex::Object(o) => regexp_data(o).expect("RegExp object"),
            HostRegex::Fresh(d) => d,
        }
    }
}

/// `toHostRegex`: a RegExp is used as is; anything else is a pattern string, as `new RegExp(arg)` would read it.
pub fn to_host_regex(value: &Value, method: &str, extra_flags: &str) -> JsResult<HostRegex> {
    if let Value::Object(o) = value
        && regexp_data(o).is_some()
    {
        return Ok(HostRegex::Object(o.clone()));
    }
    let source = if value.is_undefined() {
        JsStr::empty()
    } else {
        coerce_to_string(value)
    };
    let flags: Vec<u16> = extra_flags.encode_utf16().collect();
    RegExpData::new(&source, &flags).map(HostRegex::Fresh).map_err(|e| {
        syntax_error(format!(
            "String.{method} received the string {}, which is not a valid regular expression pattern ({}). {ESCAPE_REGEX_HINT}",
            quoted(source.units()),
            e.reason()
        ))
    })
}

/// `new RegExp(pattern, flags)` / `RegExp(pattern, flags)` and regex literals.
pub fn construct_regexp(args: &[Value], proto: &Obj) -> JsResult<Obj> {
    let first = arg(args, 0);
    let pattern = match &first {
        v if as_regexp(v).is_some() => as_regexp(v)
            .expect("the guard checked as_regexp is Some")
            .source_js(),
        Value::Undefined => JsStr::empty(),
        other => coerce_to_string(other),
    };
    let flags_arg = arg(args, 1);
    let flags: JsStr = match &flags_arg {
        Value::Undefined => match as_regexp(&first) {
            Some(r) => JsStr::from(r.flags.as_str()),
            None => JsStr::empty(),
        },
        Value::String(s) => s.clone(),
        other => {
            let shown = if matches!(other, Value::Null) {
                "null"
            } else {
                other.js_typeof()
            };
            return Err(syntax_error(format!(
                "RegExp flags must be a string of flag characters (e.g. \"g\", \"gi\"), not {shown}."
            )));
        }
    };
    match RegExpData::new(&pattern, flags.units()) {
        Ok(data) => Ok(regexp_object(proto, data)),
        Err(e) => {
            let reason = e.reason();
            Err(syntax_error(
                if reason.to_ascii_lowercase().contains("flag") {
                    format!(
                        "new RegExp(...) received invalid flags {} ({reason}). Valid flags are d, g, i, m, s, u, v, and y.",
                        quoted(flags.units())
                    )
                } else {
                    format!(
                        "new RegExp(...) received {}, which is not a valid regular expression pattern ({reason}). {ESCAPE_REGEX_HINT}",
                        quoted(pattern.units())
                    )
                },
            ))
        }
    }
}

/// A regex literal, or a host RegExp crossing into the program.
pub fn construct_regexp_literal(rt: &Rt, pattern: &str, flags: &str) -> JsResult<Obj> {
    construct_regexp(
        &[Value::str(pattern), Value::str(flags)],
        &rt.builtins.regexp,
    )
}

/// A fresh copy of a RegExp object (`structuredClone`): same pattern and flags, `lastIndex` 0.
pub fn clone_regexp(rt: &Rt, data: &RegExpData) -> Obj {
    regexp_object(&rt.builtins.regexp, data.copy())
}
