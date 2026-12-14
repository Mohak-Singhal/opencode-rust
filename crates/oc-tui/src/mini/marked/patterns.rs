//! Compiled regexes of the marked block grammar.

use crate::mini::marked_rules as rules;
use fancy_regex::Regex;
use once_cell::sync::Lazy;

pub(super) fn re(s: &str) -> Regex {
    Regex::new(s).unwrap_or_else(|e| panic!("bad regex {s}: {e}"))
}

pub(super) static BLANK: Lazy<regex::Regex> =
    Lazy::new(|| regex::Regex::new(r"^[ \t]*$").expect("constant regex pattern is valid"));
pub(super) static NEWLINE: Lazy<Regex> = Lazy::new(|| re(rules::NEWLINE));
pub(super) static CODE: Lazy<Regex> = Lazy::new(|| re(rules::CODE));
pub(super) static FENCES: Lazy<Regex> = Lazy::new(|| re(rules::FENCES));
pub(super) static HEADING: Lazy<Regex> = Lazy::new(|| re(rules::HEADING));
pub(super) static HR: Lazy<Regex> = Lazy::new(|| re(rules::HR));
pub(super) static BLOCKQUOTE: Lazy<Regex> = Lazy::new(|| re(rules::BLOCKQUOTE));
pub(super) static LIST: Lazy<Regex> = Lazy::new(|| re(rules::LIST));
pub(super) static HTML: Lazy<Regex> = Lazy::new(|| re(rules::HTML));
pub(super) static DEF: Lazy<Regex> = Lazy::new(|| re(rules::DEF));
pub(super) static TABLE: Lazy<Regex> = Lazy::new(|| re(rules::TABLE));
pub(super) static LHEADING: Lazy<Regex> = Lazy::new(|| re(rules::LHEADING));
pub(super) static PARAGRAPH: Lazy<Regex> = Lazy::new(|| re(rules::PARAGRAPH));
pub(super) static TEXT: Lazy<Regex> = Lazy::new(|| re(rules::TEXT));
pub(super) static ANY_PUNCT: Lazy<Regex> = Lazy::new(|| re(rules::ANY_PUNCTUATION));

pub(super) static CODE_REMOVE_INDENT: Lazy<regex::Regex> = Lazy::new(|| {
    regex::Regex::new(r"(?m)^(?: {1,4}| {0,3}\t)").expect("constant regex pattern is valid")
});
pub(super) static INDENT_CODE_COMP: Lazy<regex::Regex> =
    Lazy::new(|| regex::Regex::new(r"^(\s+)(?:```)").expect("constant regex pattern is valid"));
pub(super) static BLOCKQUOTE_START: Lazy<regex::Regex> =
    Lazy::new(|| regex::Regex::new(r"^ {0,3}>").expect("constant regex pattern is valid"));
pub(super) static BQ_SETEXT: Lazy<Regex> = Lazy::new(|| re(r"\n {0,3}((?:=+|-+) *)(?=\n|$)"));
pub(super) static BQ_SETEXT2: Lazy<regex::Regex> = Lazy::new(|| {
    regex::Regex::new(r"(?m)^ {0,3}>[ \t]?").expect("constant regex pattern is valid")
});
pub(super) static LIST_IS_TASK: Lazy<regex::Regex> =
    Lazy::new(|| regex::Regex::new(r"^\[[ xX]\] +\S").expect("constant regex pattern is valid"));
pub(super) static LIST_REPLACE_TASK: Lazy<regex::Regex> =
    Lazy::new(|| regex::Regex::new(r"^\[[ xX]\] +").expect("constant regex pattern is valid"));
pub(super) static LIST_TASK_CHECKBOX: Lazy<regex::Regex> =
    Lazy::new(|| regex::Regex::new(r"\[[ xX]\]").expect("constant regex pattern is valid"));
pub(super) static DOUBLE_BLANK: Lazy<regex::Regex> =
    Lazy::new(|| regex::Regex::new(r"\n[ \t]*\n[ \t]*$").expect("constant regex pattern is valid"));
pub(super) static ANY_LINE: Lazy<regex::Regex> =
    Lazy::new(|| regex::Regex::new(r"\n.*\n").expect("constant regex pattern is valid"));
