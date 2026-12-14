//! Command words as the directory analysis sees them: PowerShell and bash parts, directory-command
//! unwrapping, and checks for static words and wildcards.

use std::sync::LazyLock;

use regex::Regex;

use super::CWD;
use crate::shell::scan;

/// A command word as the directory analysis sees it: `command_parameter` for PowerShell `-Name` tokens, else `word`.
#[derive(Clone)]
pub(super) struct Part {
    pub(super) parameter: bool,
    pub(super) text: String,
    pub(super) raw: String,
    pub(super) unquoted_tilde: bool,
}

static RE_POWERSHELL_PARAMETER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^-[A-Za-z_?][A-Za-z0-9_?-]*(?::|$)").expect("constant regex"));
static RE_QUOTE_OR_BACKTICK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"['"`]"#).expect("constant regex"));

/// `String.prototype.slice(0, end)` where `end` may be `-1` (`indexOf` miss): drops the last UTF-16 unit.
fn js_slice_to(text: &str, end: Option<usize>) -> String {
    match end {
        Some(end) => text[..end].to_string(),
        None => {
            let mut chars = text.chars();
            chars.next_back();
            chars.as_str().to_string()
        }
    }
}

pub(super) fn powershell_parts(words: &[String], cooked: &[String]) -> Vec<Part> {
    let mut parts = vec![];
    for (index, raw) in words.iter().enumerate() {
        let text = if !raw.contains("`$") && RE_QUOTE_OR_BACKTICK.is_match(raw) {
            cooked.get(index).cloned().unwrap_or_else(|| raw.clone())
        } else {
            raw.replace("`$", "\0")
        };
        let part = |parameter: bool, text: String, raw: String| Part {
            parameter,
            text,
            raw,
            unquoted_tilde: false,
        };
        if !RE_POWERSHELL_PARAMETER.is_match(raw) {
            parts.push(part(false, text, raw.clone()));
            continue;
        }
        match text.find(':') {
            Some(colon) => {
                let raw_colon = raw.find(':');
                if colon + 1 < text.len() {
                    parts.push(part(
                        true,
                        text[..colon].to_string(),
                        js_slice_to(raw, raw_colon),
                    ));
                    let raw_value = match raw_colon {
                        Some(raw_colon) => raw[raw_colon + 1..].to_string(),
                        None => raw.clone(),
                    };
                    parts.push(part(false, text[colon + 1..].to_string(), raw_value));
                } else {
                    parts.push(part(true, text[..colon].to_string(), raw.clone()));
                }
            }
            None => parts.push(part(true, text, raw.clone())),
        }
    }
    parts
}

pub(super) fn bash_parts(item: &scan::Command) -> Vec<Part> {
    item.raw_words
        .iter()
        .enumerate()
        .map(|(index, raw)| {
            let word = item.words.get(index).unwrap_or(raw);
            Part {
                parameter: false,
                text: if is_static_bash_word(raw) {
                    word.replace('$', "\0")
                } else {
                    "$".to_string()
                },
                raw: raw.clone(),
                unquoted_tilde: raw.starts_with('~'),
            }
        })
        .collect()
}

pub(super) fn is_foreach_head(word: &str) -> bool {
    let lower = word.to_lowercase();
    lower == "foreach" || lower.starts_with("foreach-")
}

/// The offset of the directory command within `raw_words`: 0 for `cd …`, past `builtin`/`command` wrappers
/// (and their options) for Bash. `command -v cd` only looks the command up.
pub(super) fn unwrap_directory_command(raw_words: &[String], powershell: bool) -> Option<usize> {
    let head = raw_words.first().map(|w| {
        if powershell {
            w.to_lowercase()
        } else {
            w.clone()
        }
    });
    if CWD.contains(&head.as_deref().unwrap_or("")) {
        return Some(0);
    }
    if powershell {
        return None;
    }
    static LOOKUP_FLAG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^-[p]*[vV]").expect("constant regex"));
    let mut index = 0;
    while let Some(wrapper @ ("builtin" | "command")) = raw_words.get(index).map(String::as_str) {
        index += 1;
        while let Some(flag) = raw_words.get(index).filter(|w| w.starts_with('-')) {
            index += 1;
            if flag == "--" {
                break;
            }
            if wrapper == "command" && LOOKUP_FLAG.is_match(flag) {
                return None;
            }
        }
    }
    (index > 0 && CWD.contains(&raw_words.get(index).map(String::as_str).unwrap_or("")))
        .then_some(index)
}

/// Whether a Bash word expands to exactly its cooked text: no expansions, brace lists or ranges, and no globs
/// in a dot-leading path segment (`.?`, `.[.]` can match `..`).
fn is_static_bash_word(raw: &str) -> bool {
    #[derive(PartialEq)]
    enum Quote {
        Single,
        Double,
        Ansi,
    }
    struct Track {
        segment_started: bool,
        segment_leading_dot: bool,
        segment_glob: bool,
        has_ansi_escape: bool,
        has_unquoted_glob: bool,
    }
    impl Track {
        fn record(&mut self, c: char, unquoted_glob: bool) -> bool {
            if unquoted_glob {
                self.has_unquoted_glob = true;
            }
            if self.has_ansi_escape && self.has_unquoted_glob {
                return false;
            }
            if c == '/' {
                self.segment_started = false;
                self.segment_leading_dot = false;
                self.segment_glob = false;
                return true;
            }
            if !self.segment_started {
                self.segment_started = true;
                self.segment_leading_dot = c == '.';
            }
            if unquoted_glob {
                self.segment_glob = true;
            }
            !(self.segment_leading_dot && self.segment_glob)
        }
    }
    let dynamic_next =
        |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || "_@*#?$!({[-".contains(c));
    let chars: Vec<char> = raw.chars().collect();
    let mut quote: Option<Quote> = None;
    let mut track = Track {
        segment_started: false,
        segment_leading_dot: false,
        segment_glob: false,
        has_ansi_escape: false,
        has_unquoted_glob: false,
    };
    let mut braces: Vec<bool> = vec![];
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        let next = chars.get(index + 1).copied();
        let continuation = next == Some('\\') && chars.get(index + 2) == Some(&'\n');
        match quote {
            Some(Quote::Single) => {
                if c == '\'' {
                    quote = None;
                } else if !track.record(c, false) {
                    return false;
                }
            }
            Some(Quote::Ansi) => {
                if c == '\\' {
                    track.has_ansi_escape = true;
                    if track.has_unquoted_glob {
                        return false;
                    }
                    index += 1;
                } else if c == '\'' {
                    quote = None;
                } else if !track.record(c, false) {
                    return false;
                }
            }
            Some(Quote::Double) => {
                if c == '\\' && next.is_some_and(|n| "$`\"\\\n".contains(n)) {
                    index += 1;
                    if next != Some('\n')
                        && !track.record(next.expect("is_some_and checked above"), false)
                    {
                        return false;
                    }
                } else if c == '"' {
                    quote = None;
                } else if c == '`'
                    || (c == '$' && (dynamic_next(next) || continuation))
                    || !track.record(c, false)
                {
                    return false;
                }
            }
            None => {
                if c == '\\' {
                    index += 1;
                    // A trailing backslash records nothing (`raw[index + 1] ?? ""`).
                    if let Some(next) = next
                        && next != '\n'
                        && !track.record(next, false)
                    {
                        return false;
                    }
                } else if c == '\'' {
                    quote = Some(Quote::Single);
                } else if c == '"' {
                    quote = Some(Quote::Double);
                } else if c == '$' && next == Some('\'') {
                    quote = Some(Quote::Ansi);
                    index += 1;
                } else if c == '$' && next == Some('"') {
                    quote = Some(Quote::Double);
                    index += 1;
                } else if c == '`'
                    || ((c == '<' || c == '>' || c == '=') && next == Some('('))
                    || (c == '$' && (dynamic_next(next) || continuation))
                {
                    return false;
                } else if c == '{' {
                    braces.push(false);
                    if !track.record(c, false) {
                        return false;
                    }
                } else {
                    if !braces.is_empty() && (c == ',' || (c == '.' && next == Some('.'))) {
                        *braces.last_mut().expect("braces checked non-empty") = true;
                    }
                    if c == '}' && !braces.is_empty() {
                        if braces.pop() == Some(true) || !track.record(c, false) {
                            return false;
                        }
                    } else if !track.record(c, c == '*' || c == '?' || c == '[') {
                        return false;
                    }
                }
            }
        }
        index += 1;
    }
    quote.is_none()
}

/// Whether a PowerShell path has a wildcard in a dot-leading segment, which can match `..`.
pub(super) fn has_powershell_dot_wildcard(raw: &str) -> bool {
    struct Track {
        segment_started: bool,
        segment_leading_dot: bool,
        segment_glob: bool,
        has_quote_escape: bool,
        has_unquoted_glob: bool,
    }
    impl Track {
        fn record(&mut self, c: Option<char>, unquoted_glob: bool) -> bool {
            if unquoted_glob {
                self.has_unquoted_glob = true;
            }
            if self.has_quote_escape && self.has_unquoted_glob {
                return true;
            }
            if c == Some('/') || c == Some('\\') {
                self.segment_started = false;
                self.segment_leading_dot = false;
                self.segment_glob = false;
                return false;
            }
            if !self.segment_started {
                self.segment_started = true;
                self.segment_leading_dot = c == Some('.');
            }
            if unquoted_glob {
                self.segment_glob = true;
            }
            self.segment_leading_dot && self.segment_glob
        }
    }
    let chars: Vec<char> = raw.chars().collect();
    let mut quote: Option<char> = None;
    let mut track = Track {
        segment_started: false,
        segment_leading_dot: false,
        segment_glob: false,
        has_quote_escape: false,
        has_unquoted_glob: false,
    };
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        let next = chars.get(index + 1).copied();
        match quote {
            Some('\'') => {
                if c == '\'' && next == Some('\'') {
                    index += 1;
                    if track.record(Some('\''), false) {
                        return true;
                    }
                } else if c == '\'' {
                    quote = None;
                } else if track.record(Some(c), false) {
                    return true;
                }
            }
            Some(_) => {
                if c == '`' {
                    track.has_quote_escape = true;
                    if track.has_unquoted_glob {
                        return true;
                    }
                    index += 1;
                } else if c == '"' && next == Some('"') {
                    index += 1;
                    if track.record(Some('"'), false) {
                        return true;
                    }
                } else if c == '"' {
                    quote = None;
                } else if track.record(Some(c), false) {
                    return true;
                }
            }
            None => {
                if c == '`' {
                    index += 1;
                    // `raw[index + 1] ?? ""` records an empty segment start after a trailing backtick.
                    if track.record(next, false) {
                        return true;
                    }
                } else if c == '\'' || c == '"' {
                    quote = Some(c);
                } else if track.record(Some(c), c == '*' || c == '?' || c == '[') {
                    return true;
                }
            }
        }
        index += 1;
    }
    false
}

/// `Wildcard.match` (`core/src/util/wildcard.ts`).
pub(super) fn wildcard_match(input: &str, pattern: &str) -> bool {
    oc_util::wildcard::matches(input, pattern)
}
