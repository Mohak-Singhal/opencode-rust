//! Portable shell scanner (`core/src/shell/scan.ts`): a hand-written bash/zsh/posix and PowerShell
//! command scanner used for permission analysis. Line-by-line port of the upstream TypeScript.
//!
//! Indexing: upstream walks JavaScript strings by UTF-16 code unit. This port walks Unicode scalar
//! values (`char`s), which is identical for BMP text. `Command::word_ends` are byte offsets into
//! `Command::resource`.

// reason: line-by-line port of the upstream scanner keeps its nested branches and explicit state parameters.
#![allow(
    clippy::collapsible_if,
    clippy::if_same_then_else,
    clippy::enum_variant_names,
    clippy::too_many_arguments
)]

use std::cell::RefCell;
use std::rc::Rc;

use fancy_regex::Regex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpaqueReason {
    CommandSubstitution,
    CompoundCommand,
    DynamicCommandName,
    DynamicExecution,
    Heredoc,
    InvalidRedirect,
    InvalidStructure,
    UnsupportedEscape,
    UnterminatedEscape,
    UnterminatedQuote,
}

impl OpaqueReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            OpaqueReason::CommandSubstitution => "command-substitution",
            OpaqueReason::CompoundCommand => "compound-command",
            OpaqueReason::DynamicCommandName => "dynamic-command-name",
            OpaqueReason::DynamicExecution => "dynamic-execution",
            OpaqueReason::Heredoc => "heredoc",
            OpaqueReason::InvalidRedirect => "invalid-redirect",
            OpaqueReason::InvalidStructure => "invalid-structure",
            OpaqueReason::UnsupportedEscape => "unsupported-escape",
            OpaqueReason::UnterminatedEscape => "unterminated-escape",
            OpaqueReason::UnterminatedQuote => "unterminated-quote",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Command {
    pub resource: String,
    pub words: Vec<String>,
    pub raw_words: Vec<String>,
    /// Exclusive raw-token ends (byte offsets) relative to `resource`, for source-shaped permission prefixes.
    pub word_ends: Option<Vec<usize>>,
    pub statement_head: bool,
    pub declaration: bool,
    /// Words before the first redirect when redirects appear between arguments.
    pub redirect_word_count: Option<usize>,
    /// Exclusive prefix end (in chars) relative to `resource` for commandless or group redirects.
    pub redirect_prefix_end: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanOutcome {
    Scanned(Vec<Command>),
    Opaque(OpaqueReason),
}

/// Bash and Zsh name those shells. Posix covers sh, dash, and any other shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Bash,
    Zsh,
    Posix,
}

use OpaqueReason as O;

type R<T> = Result<T, OpaqueReason>;
type CmdRef = Rc<RefCell<Command>>;

// ---------------------------------------------------------------------------------------------
// Input helpers

pub(crate) struct Input {
    chars: Vec<char>,
    s: String,
    /// Byte offset of each char index, plus the total length.
    byte: Vec<usize>,
}

impl Input {
    pub(crate) fn new(s: &str) -> Self {
        let mut chars = Vec::with_capacity(s.len());
        let mut byte = Vec::with_capacity(s.len() + 1);
        for (offset, c) in s.char_indices() {
            chars.push(c);
            byte.push(offset);
        }
        byte.push(s.len());
        Input {
            chars,
            s: s.to_string(),
            byte,
        }
    }
    fn len(&self) -> usize {
        self.chars.len()
    }
    fn at(&self, i: usize) -> Option<char> {
        self.chars.get(i).copied()
    }
    fn ati(&self, i: isize) -> Option<char> {
        if i < 0 { None } else { self.at(i as usize) }
    }
    fn is(&self, i: usize, c: char) -> bool {
        self.at(i) == Some(c)
    }
    /// `String.prototype.slice` with clamping.
    fn slice(&self, a: usize, b: usize) -> &str {
        let a = a.min(self.len());
        let b = b.min(self.len());
        if a >= b {
            ""
        } else {
            &self.s[self.byte[a]..self.byte[b]]
        }
    }
    fn slice_from(&self, a: usize) -> &str {
        self.slice(a, self.len())
    }
    fn starts_with(&self, pat: &str, at: usize) -> bool {
        if at > self.len() {
            return pat.is_empty();
        }
        self.s[self.byte[at]..].starts_with(pat)
    }
    fn char_index_of_byte(&self, b: usize) -> usize {
        match self.byte.binary_search(&b) {
            Ok(i) => i,
            Err(i) => i,
        }
    }
    fn index_of(&self, pat: &str, from: usize) -> Option<usize> {
        if from > self.len() {
            return if pat.is_empty() {
                Some(self.len())
            } else {
                None
            };
        }
        let start = self.byte[from];
        self.s[start..]
            .find(pat)
            .map(|b| self.char_index_of_byte(start + b))
    }
    fn index_of_char(&self, c: char, from: usize) -> Option<usize> {
        (from..self.len()).find(|&i| self.chars[i] == c)
    }
    fn includes(&self, pat: &str, from: usize) -> bool {
        self.index_of(pat, from).is_some()
    }
    /// Sticky match: length in chars of the match of `re` (anchored with `^`) at char index `at`.
    fn sticky(&self, re: &Regex, at: usize) -> Option<usize> {
        if at > self.len() {
            return None;
        }
        let rest = &self.s[self.byte[at]..];
        match re.find(rest) {
            Ok(Some(m)) if m.start() == 0 => Some(rest[..m.end()].chars().count()),
            _ => None,
        }
    }
    fn sticky_caps(&self, re: &Regex, at: usize) -> Option<Vec<Option<String>>> {
        if at > self.len() {
            return None;
        }
        let rest = &self.s[self.byte[at]..];
        match re.captures(rest) {
            Ok(Some(c)) if c.get(0).map(|m| m.start()) == Some(0) => Some(
                (0..c.len())
                    .map(|i| c.get(i).map(|m| m.as_str().to_string()))
                    .collect(),
            ),
            _ => None,
        }
    }
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid scanner regex")
}

/// Anchored ("sticky") regex.
fn sticky(pattern: &str) -> Regex {
    re(&format!("^(?:{pattern})"))
}

fn test(regex: &Regex, text: &str) -> bool {
    regex.is_match(text).unwrap_or(false)
}

/// JavaScript `\s`.
pub(crate) fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

/// JavaScript `String.prototype.trim`.
pub(crate) fn js_trim(s: &str) -> &str {
    s.trim_matches(js_space)
}

fn js_trim_end(s: &str) -> &str {
    s.trim_end_matches(js_space)
}

const JS_SPACE_CLASS: &str = r"\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";

/// Expand JavaScript-specific escapes in a regex source: `\s`, `\S`, `\d`, `\w`.
fn js(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len() + 16);
    let mut chars = pattern.chars().peekable();
    let mut in_class = false;
    while let Some(c) = chars.next() {
        if c == '\\' {
            let Some(n) = chars.next() else {
                out.push(c);
                break;
            };
            match n {
                's' if in_class => out.push_str(JS_SPACE_CLASS),
                's' => out.push_str(&format!("[{JS_SPACE_CLASS}]")),
                'S' if !in_class => out.push_str(&format!("[^{JS_SPACE_CLASS}]")),
                'd' if in_class => out.push_str("0-9"),
                'd' => out.push_str("[0-9]"),
                'w' if in_class => out.push_str("A-Za-z0-9_"),
                'w' => out.push_str("[A-Za-z0-9_]"),
                _ => {
                    out.push('\\');
                    out.push(n);
                }
            }
            continue;
        }
        if c == '[' && !in_class {
            in_class = true;
        } else if c == ']' && in_class {
            in_class = false;
        }
        out.push(c);
    }
    out
}

macro_rules! regex {
    ($name:ident, sticky $pat:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| sticky(&js($pat)));
    };
    ($name:ident, $pat:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| re(&js($pat)));
    };
}

fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

const MAX_INPUT_LENGTH: usize = 64 * 1024;
const MAX_SUBSTITUTION_DEPTH: usize = 32;

mod bash;
mod powershell;
pub use bash::scan;
pub use powershell::scan_powershell;

#[cfg(test)]
pub(crate) mod golden;

#[cfg(test)]
mod tests;
