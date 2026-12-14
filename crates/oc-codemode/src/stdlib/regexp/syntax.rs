//! Early errors for regular expression patterns, reported with the texts JavaScriptCore's Yarr parser uses (the
//! upstream host engine): `new RegExp("(")` fails with "missing )", `"[b-a]"` with "range out of order in character
//! class", and so on. The walk follows Yarr's parse order so the first error found is the one JSC reports; matching
//! itself is left to `regress`. Also collects the capture-group names the match results need.

use std::collections::HashMap;

mod classes;
mod escapes;
mod terms;

/// Yarr's error texts (`YarrErrorCode.cpp`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorCode {
    QuantifierOutOfOrder,
    QuantifierWithoutAtom,
    QuantifierIncomplete,
    CantQuantifyAtom,
    MissingParentheses,
    BracketUnmatched,
    ParenthesesUnmatched,
    ParenthesesTypeInvalid,
    InvalidGroupName,
    DuplicateGroupName,
    CharacterClassUnmatched,
    CharacterClassRangeOutOfOrder,
    CharacterClassRangeInvalid,
    ClassStringDisjunctionUnmatched,
    EscapeUnterminated,
    InvalidUnicodeEscape,
    InvalidUnicodeCodePointEscape,
    InvalidBackreference,
    InvalidNamedBackReference,
    InvalidIdentityEscape,
    InvalidOctalEscape,
    InvalidControlLetterEscape,
    InvalidUnicodePropertyExpression,
    InvalidClassSetOperation,
    NegatedClassSetMayContainStrings,
    InvalidClassSetCharacter,
    InvalidRegularExpressionModifier,
    TooManyDisjunctions,
}

impl ErrorCode {
    pub fn message(self) -> &'static str {
        match self {
            ErrorCode::QuantifierOutOfOrder => "numbers out of order in {} quantifier",
            ErrorCode::QuantifierWithoutAtom => "nothing to repeat",
            ErrorCode::QuantifierIncomplete => "incomplete {} quantifier for Unicode pattern",
            ErrorCode::CantQuantifyAtom => "invalid quantifier",
            ErrorCode::MissingParentheses => "missing )",
            ErrorCode::BracketUnmatched => "unmatched ] or } bracket for Unicode pattern",
            ErrorCode::ParenthesesUnmatched => "unmatched parentheses",
            ErrorCode::ParenthesesTypeInvalid => "unrecognized character after (?",
            ErrorCode::InvalidGroupName => "invalid group specifier name",
            ErrorCode::DuplicateGroupName => "duplicate group specifier name",
            ErrorCode::CharacterClassUnmatched => "missing terminating ] for character class",
            ErrorCode::CharacterClassRangeOutOfOrder => "range out of order in character class",
            ErrorCode::CharacterClassRangeInvalid => {
                "invalid range in character class for Unicode pattern"
            }
            ErrorCode::ClassStringDisjunctionUnmatched => {
                "missing terminating } for class string disjunction"
            }
            ErrorCode::EscapeUnterminated => "\\ at end of pattern",
            ErrorCode::InvalidUnicodeEscape => "invalid Unicode \\u escape",
            ErrorCode::InvalidUnicodeCodePointEscape => "invalid Unicode code point \\u{} escape",
            ErrorCode::InvalidBackreference => "invalid backreference for Unicode pattern",
            ErrorCode::InvalidNamedBackReference => "invalid \\k<> named backreference",
            ErrorCode::InvalidIdentityEscape => "invalid escaped character for Unicode pattern",
            ErrorCode::InvalidOctalEscape => "invalid octal escape for Unicode pattern",
            ErrorCode::InvalidControlLetterEscape => "invalid \\c escape for Unicode pattern",
            ErrorCode::InvalidUnicodePropertyExpression => "invalid property expression",
            ErrorCode::InvalidClassSetOperation => "invalid operation in class set",
            ErrorCode::NegatedClassSetMayContainStrings => "negated class set may contain strings",
            ErrorCode::InvalidClassSetCharacter => "invalid class set character",
            ErrorCode::InvalidRegularExpressionModifier => "invalid regular expression modifier",
            ErrorCode::TooManyDisjunctions => "too many nested disjunctions",
        }
    }
}

type R<T> = Result<T, ErrorCode>;

/// What a successful validation learned about the pattern.
#[derive(Debug, Default, Clone)]
pub struct PatternInfo {
    /// One entry per capture group, in pattern order: its name, if any.
    pub group_names: Vec<Option<String>>,
    /// Each `\k<name>` backreference outside a class: its span in [`pattern_chars`] and the name.
    pub named_refs: Vec<(usize, usize, String)>,
    /// Positions of literal `&` operands in v-mode classes (the matcher reads them escaped).
    pub class_ampersands: Vec<usize>,
    /// Every group name (in `(?<name>` and `\k<name>`): its span through the closing `>`, and the name.
    pub name_spans: Vec<(usize, usize, String)>,
}

impl PatternInfo {
    pub fn has_named_groups(&self) -> bool {
        self.group_names.iter().any(|n| n.is_some())
    }
}

/// The pattern as the matcher reads it: code points in Unicode mode, code units otherwise.
pub fn pattern_chars(units: &[u16], unicode: bool) -> Vec<u32> {
    if !unicode {
        return units.iter().map(|&u| u as u32).collect();
    }
    let mut out = Vec::with_capacity(units.len());
    let mut i = 0;
    while i < units.len() {
        let c = units[i];
        if (0xD800..0xDC00).contains(&c)
            && i + 1 < units.len()
            && (0xDC00..0xE000).contains(&units[i + 1])
        {
            out.push(0x10000 + (((c as u32) - 0xD800) << 10) + ((units[i + 1] as u32) - 0xDC00));
            i += 2;
        } else {
            out.push(c as u32);
            i += 1;
        }
    }
    out
}

const INFINITE: u64 = u32::MAX as u64;
const MAX_NESTING: usize = 1000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    Capture,
    NonCapture,
    Lookahead,
    Lookbehind,
    Modifier,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Token {
    None,
    Atom,
    Lookbehind,
}

/// Duplicate-name bookkeeping for one disjunction: names may repeat only across alternatives.
#[derive(Default)]
struct NameFrame {
    current: Vec<String>,
    done: Vec<String>,
}

/// A class atom outside v-mode: one character or a built-in class such as `\d`.
enum ClassAtom {
    Char(u32),
    Builtin,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClassState {
    Empty,
    CachedCharacter(u32),
    CachedCharacterHyphen(u32),
    AfterCharacterClass,
    AfterCharacterClassHyphen,
}

struct Parser<'a> {
    s: &'a [u32],
    i: usize,
    unicode: bool,
    sets: bool,
    has_named: bool,
    total_groups: usize,
    names: Vec<Option<String>>,
    stack: Vec<Group>,
    frames: Vec<NameFrame>,
    max_backref: u64,
    named_refs: Vec<String>,
    ref_spans: Vec<(usize, usize, String)>,
    ampersands: Vec<usize>,
    name_spans: Vec<(usize, usize, String)>,
}

fn is_digit(c: u32) -> bool {
    (b'0' as u32..=b'9' as u32).contains(&c)
}

fn hex_value(c: u32) -> Option<u32> {
    char::from_u32(c).and_then(|ch| ch.to_digit(16))
}

fn is_syntax_char(c: u32) -> bool {
    matches!(
        char::from_u32(c),
        Some('^' | '$' | '\\' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|')
    )
}

fn ch(c: char) -> u32 {
    c as u32
}

/// Whether `\p{...}`/`\P{...}` names a property; `Some(true)` for a property of strings (v-mode only).
fn property_kind(body: &[u32], sets: bool) -> Option<bool> {
    type Cache = HashMap<(Vec<u32>, bool), Option<bool>>;
    thread_local! {
        static CACHE: std::cell::RefCell<Cache> = std::cell::RefCell::new(HashMap::new());
    }
    let key = (body.to_vec(), sets);
    if let Some(hit) = CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return hit;
    }
    let build = |negated: bool, flags: &str| {
        let mut p: Vec<u32> = vec![ch('\\'), ch(if negated { 'P' } else { 'p' }), ch('{')];
        p.extend_from_slice(body);
        p.push(ch('}'));
        regress::Regex::from_unicode(p.into_iter(), flags).is_ok()
    };
    let result = if build(false, "u") {
        Some(false)
    } else if sets && build(false, "v") {
        Some(true)
    } else {
        None
    };
    CACHE.with(|c| c.borrow_mut().insert(key, result));
    result
}

impl Parser<'_> {
    fn at_end(&self) -> bool {
        self.i >= self.s.len()
    }
    fn peek(&self) -> Option<u32> {
        self.s.get(self.i).copied()
    }
    fn peek_at(&self, k: usize) -> Option<u32> {
        self.s.get(self.i + k).copied()
    }
    fn peek_is(&self, c: char) -> bool {
        self.peek() == Some(c as u32)
    }
    fn try_consume(&mut self, c: char) -> bool {
        if self.peek_is(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn peek_is_digit(&self) -> bool {
        self.peek().is_some_and(is_digit)
    }
    fn consume_number(&mut self) -> u64 {
        let mut n: u64 = 0;
        while let Some(c) = self.peek() {
            if !is_digit(c) {
                break;
            }
            n = (n * 10 + (c - ch('0')) as u64).min(INFINITE);
            self.i += 1;
        }
        n
    }

    /// Prescan: whether any `(?<name>` group exists, and how many capture groups there are.
    fn prescan(&mut self) {
        let s = self.s;
        let mut i = 0;
        let mut depth = 0usize;
        while i < s.len() {
            let c = s[i];
            if c == ch('\\') {
                i += 2;
                continue;
            }
            if depth > 0 {
                if c == ch(']') {
                    depth -= 1;
                } else if c == ch('[') && self.sets {
                    depth += 1;
                }
                i += 1;
                continue;
            }
            if c == ch('[') {
                depth = 1;
            } else if c == ch('(') {
                if s.get(i + 1) == Some(&ch('?')) {
                    if s.get(i + 2) == Some(&ch('<'))
                        && !matches!(s.get(i + 3).copied(), Some(x) if x == ch('=') || x == ch('!'))
                    {
                        self.has_named = true;
                        self.total_groups += 1;
                    }
                } else {
                    self.total_groups += 1;
                }
            }
            i += 1;
        }
    }
}

/// Validates `pattern` (UTF-16) for the given mode, reporting the first error JSC would.
pub fn validate(pattern: &[u16], unicode: bool, sets: bool) -> Result<PatternInfo, ErrorCode> {
    let chars = pattern_chars(pattern, unicode || sets);
    let mut p = Parser {
        s: &chars,
        i: 0,
        unicode: unicode || sets,
        sets,
        has_named: false,
        total_groups: 0,
        names: Vec::new(),
        stack: Vec::new(),
        frames: Vec::new(),
        max_backref: 0,
        named_refs: Vec::new(),
        ref_spans: Vec::new(),
        ampersands: Vec::new(),
        name_spans: Vec::new(),
    };
    p.run()?;
    Ok(PatternInfo {
        group_names: p.names,
        named_refs: p.ref_spans,
        class_ampersands: p.ampersands,
        name_spans: p.name_spans,
    })
}

/// The pattern the matcher compiles, with two rewrites `regress` needs to match like JS:
/// - a `\k<name>` naming several groups (duplicate names in different alternatives) becomes `(?:\i\j...)` over all
///   of them: at most one of those groups participates and the others match empty, so the backreference reads
///   whichever one did;
/// - a literal `&` operand in a v-mode class is escaped (`[a&b]`);
/// - group names become plain ASCII (`n0`, `n1`, ...; results are keyed by our own name table), so names written
///   with escapes or as surrogate pairs in a non-Unicode pattern compile.
pub fn matcher_chars(chars: Vec<u32>, info: &PatternInfo) -> Vec<u32> {
    let duplicated = |name: &str| {
        info.group_names
            .iter()
            .filter(|n| n.as_deref() == Some(name))
            .count()
            > 1
    };
    let mut edits: Vec<(usize, usize, Vec<u32>)> = Vec::new();
    for (start, end, name) in &info.named_refs {
        if !duplicated(name) {
            continue;
        }
        let mut text = String::from("(?:");
        for (index, group) in info.group_names.iter().enumerate() {
            if group.as_deref() == Some(name.as_str()) {
                text.push_str(&format!("\\{}", index + 1));
            }
        }
        text.push(')');
        edits.push((*start, *end, text.chars().map(|c| c as u32).collect()));
    }
    for &at in &info.class_ampersands {
        edits.push((at, at + 1, vec![ch('\\'), ch('&')]));
    }
    let mut distinct: Vec<&str> = Vec::new();
    for (start, end, name) in &info.name_spans {
        let inside_ref = info
            .named_refs
            .iter()
            .any(|(s, e, n)| duplicated(n) && *s <= *start && *end <= *e);
        if inside_ref {
            continue;
        }
        let index = distinct
            .iter()
            .position(|d| *d == name.as_str())
            .unwrap_or_else(|| {
                distinct.push(name);
                distinct.len() - 1
            });
        edits.push((
            *start,
            *end,
            format!("n{index}>").chars().map(|c| c as u32).collect(),
        ));
    }
    if edits.is_empty() {
        return chars;
    }
    edits.sort_by_key(|e| e.0);
    let mut out = Vec::with_capacity(chars.len() + 16);
    let mut at = 0;
    for (start, end, replacement) in edits {
        out.extend_from_slice(&chars[at..start]);
        out.extend(replacement);
        at = end;
    }
    out.extend_from_slice(&chars[at..]);
    out
}
