//! `RegExp`: construction, `exec`/`test`/`toString`, the flag and `lastIndex` accessors, `RegExp.escape`, and the
//! regular-expression halves of the String methods (`match`, `matchAll`, `replace`, `search`, `split`). Port of
//! `stdlib/regexp.ts`. Upstream delegates matching to the host engine (JavaScriptCore); here `regress` matches over
//! UTF-16, early errors carry Yarr's texts (see [`syntax`]), and the `RegExp.prototype[Symbol.*]` algorithms that
//! the host String methods run are implemented after the spec, with one shared `lastIndex` per RegExp object.

pub mod sticky;
pub mod syntax;

mod compile;
mod global;
mod matching;
mod symbols;

use compile::{CACHE, engine_reason};
pub use compile::{
    CompileError, HostRegex, as_regexp, clone_regexp, construct_regexp, construct_regexp_literal,
    escape_pattern, regexp_data, regexp_object, to_host_regex,
};
pub use global::{regexp_escape, regexp_global};
pub use matching::{RawMatch, advance_index, exec_raw, match_to_value, to_length};
use matching::{find_at, groups_object, slice_value};
pub use symbols::{
    MatchOutcome, capture_values, get_substitution, replace_matches, replace_with_template,
    replacer_groups, symbol_match, symbol_match_all, symbol_search, symbol_split,
};

use std::cell::Cell;
use std::rc::Rc;

use crate::data::quote_units;
use crate::interp::Rt;
use crate::interp::coerce::coerce_to_string;
use crate::interp::errors::{JsResult, syntax_error, type_error};
use crate::interp::function::{
    NResult, NativeFn, arg, constructor, method, methods, prototype_from, receiver,
};
use crate::object::{Obj, ObjKind, define_accessor, define_data};
use crate::value::{JsStr, Value};

/// The flags of a regular expression.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flags {
    pub has_indices: bool,
    pub global: bool,
    pub ignore_case: bool,
    pub multiline: bool,
    pub dot_all: bool,
    pub unicode: bool,
    pub unicode_sets: bool,
    pub sticky: bool,
}

impl Flags {
    /// Parses a flags string: known letters, each at most once, never `u` with `v`.
    pub fn parse(units: &[u16]) -> Option<Flags> {
        let mut f = Flags::default();
        for &u in units {
            let slot = match char::from_u32(u as u32)? {
                'd' => &mut f.has_indices,
                'g' => &mut f.global,
                'i' => &mut f.ignore_case,
                'm' => &mut f.multiline,
                's' => &mut f.dot_all,
                'u' => &mut f.unicode,
                'v' => &mut f.unicode_sets,
                'y' => &mut f.sticky,
                _ => return None,
            };
            if *slot {
                return None;
            }
            *slot = true;
        }
        if f.unicode && f.unicode_sets {
            return None;
        }
        Some(f)
    }
    /// The canonical `flags` string (`"dgimsuvy"` order).
    pub fn text(&self) -> String {
        let mut s = String::new();
        for (on, c) in [
            (self.has_indices, 'd'),
            (self.global, 'g'),
            (self.ignore_case, 'i'),
            (self.multiline, 'm'),
            (self.dot_all, 's'),
            (self.unicode, 'u'),
            (self.unicode_sets, 'v'),
            (self.sticky, 'y'),
        ] {
            if on {
                s.push(c);
            }
        }
        s
    }
    /// Unicode-aware matching (`u` or `v`).
    pub fn full_unicode(&self) -> bool {
        self.unicode || self.unicode_sets
    }
    fn get(&self, name: &str) -> bool {
        match name {
            "hasIndices" => self.has_indices,
            "global" => self.global,
            "ignoreCase" => self.ignore_case,
            "multiline" => self.multiline,
            "sticky" => self.sticky,
            "unicode" => self.unicode,
            "unicodeSets" => self.unicode_sets,
            "dotAll" => self.dot_all,
            _ => false,
        }
    }
}

/// A compiled pattern, shared by copies of a RegExp (`matchAll`, `split`) and by RegExps compiled from the same
/// pattern and flags.
pub struct Compiled {
    regex: regress::Regex,
    /// The pattern as the matcher reads it and its options, for the anchored variant.
    chars: Rc<[u32]>,
    options: regress::Flags,
    /// `^(?:pattern)`, used for sticky matching over the text after `lastIndex` so a failed sticky match does not
    /// scan the rest of the input; `None` when the pattern looks behind its start (`^`, `\b`, `\B`, lookbehind).
    anchored: std::cell::OnceCell<Option<regress::Regex>>,
    /// `^(?:a|b|...)` over the atoms every match starts with ([`sticky::first_atoms`]): a failing sticky match is
    /// usually rejected by testing the one character at `lastIndex`.
    probe: std::cell::OnceCell<Option<regress::Regex>>,
    /// One entry per capture group: its name, if any.
    names: Vec<Option<String>>,
    flags: Flags,
    /// The pattern as `source` reports it (escaped like JSC's `source`).
    source: JsStr,
}

impl Compiled {
    fn has_named_groups(&self) -> bool {
        self.names.iter().any(|n| n.is_some())
    }
    /// Group names in first-appearance order, without duplicates.
    fn unique_names(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for name in self.names.iter().flatten() {
            if !out.contains(&name.as_str()) {
                out.push(name);
            }
        }
        out
    }
}

/// The state of a RegExp object: its compiled pattern and the one `lastIndex` that `exec`, `test`, and the String
/// methods share.
pub struct RegExpData {
    /// The escaped `source` text.
    pub source: String,
    /// The canonical `flags` text.
    pub flags: String,
    compiled: Rc<Compiled>,
    last_index: Cell<f64>,
}

impl RegExpData {
    /// `/source/flags`, as `String(regex)` shows it.
    pub fn display(&self) -> String {
        format!("/{}/{}", self.source, self.flags)
    }
    pub fn source(&self) -> String {
        self.source.clone()
    }
    /// `display` without losing lone surrogates.
    pub fn display_js(&self) -> JsStr {
        let mut units: Vec<u16> = vec![b'/' as u16];
        units.extend_from_slice(self.compiled.source.units());
        units.push(b'/' as u16);
        units.extend(self.flags.encode_utf16());
        JsStr::from_units(units)
    }
    pub fn source_js(&self) -> JsStr {
        self.compiled.source.clone()
    }
    pub fn flag_set(&self) -> Flags {
        self.compiled.flags
    }
    pub fn last_index(&self) -> f64 {
        self.last_index.get()
    }
    pub fn set_last_index(&self, value: f64) {
        self.last_index.set(value);
    }
    /// A fresh RegExp over the same pattern and flags (`lastIndex` 0), as `new RegExp(re.source, re.flags)`.
    pub fn copy(&self) -> RegExpData {
        RegExpData {
            source: self.source.clone(),
            flags: self.flags.clone(),
            compiled: self.compiled.clone(),
            last_index: Cell::new(0.0),
        }
    }
    fn with_flags(&self, flags: Flags) -> RegExpData {
        if flags == self.compiled.flags {
            return self.copy();
        }
        // Only flags that do not change compilation (g, y, d) are ever added this way.
        let compiled = Compiled {
            regex: self.compiled.regex.clone(),
            chars: self.compiled.chars.clone(),
            options: self.compiled.options,
            anchored: self.compiled.anchored.clone(),
            probe: self.compiled.probe.clone(),
            names: self.compiled.names.clone(),
            flags,
            source: self.compiled.source.clone(),
        };
        RegExpData {
            source: self.source.clone(),
            flags: flags.text(),
            compiled: Rc::new(compiled),
            last_index: Cell::new(0.0),
        }
    }

    /// Compiles `pattern` with `flags` like `new RegExp(pattern, flags)` on the host.
    pub fn new(pattern: &JsStr, flags: &[u16]) -> Result<RegExpData, CompileError> {
        let flags = Flags::parse(flags).ok_or(CompileError::Flags)?;
        let key = (pattern.units().to_vec(), flags.text());
        if let Some(compiled) = CACHE.with(|c| c.borrow().get(&key).cloned()) {
            return Ok(RegExpData {
                source: String::from_utf16_lossy(compiled.source.units()),
                flags: key.1,
                compiled,
                last_index: Cell::new(0.0),
            });
        }
        let info = syntax::validate(pattern.units(), flags.unicode, flags.unicode_sets)
            .map_err(|code| CompileError::Pattern(code.message().to_string()))?;
        let full = flags.full_unicode();
        let chars = syntax::matcher_chars(syntax::pattern_chars(pattern.units(), full), &info);
        let options = regress::Flags {
            icase: flags.ignore_case,
            multiline: flags.multiline,
            dot_all: flags.dot_all,
            no_opt: false,
            unicode: full,
            unicode_sets: flags.unicode_sets,
        };
        let regex = regress::Regex::from_unicode(chars.iter().copied(), options)
            .map_err(|e| CompileError::Pattern(engine_reason(&e.text)))?;
        let source = escape_pattern(pattern.units());
        let compiled = Rc::new(Compiled {
            regex,
            chars: chars.into(),
            options,
            anchored: std::cell::OnceCell::new(),
            probe: std::cell::OnceCell::new(),
            names: info.group_names,
            flags,
            source,
        });
        CACHE.with(|c| {
            let mut cache = c.borrow_mut();
            if cache.len() >= 512 {
                cache.clear();
            }
            cache.insert(key.clone(), compiled.clone());
        });
        Ok(RegExpData {
            source: String::from_utf16_lossy(compiled.source.units()),
            flags: key.1,
            compiled,
            last_index: Cell::new(0.0),
        })
    }
}
