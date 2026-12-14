//! Quoting modes and the span definitions for each quoting context.

// Word text is unquoted. Quoted text follows double-quote rules. Arithmetic text, including subscripts,
// expands like double-quoted text while its matcher still lets a backslash escape any character.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum Mode {
    Word,
    Quoted,
    Arithmetic,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum ListMode {
    Array,
    Pattern,
}

pub(in super::super) struct Span {
    pub(super) open: Option<char>,
    pub(super) close: Option<char>,
    pub(super) reject: &'static str,
    pub(super) mode: Mode,
}

pub(in super::super) static SPAN_DOUBLE: Span = Span {
    open: None,
    close: Some('"'),
    reject: "",
    mode: Mode::Quoted,
};

pub(in super::super) static SPAN_HEREDOC: Span = Span {
    open: None,
    close: None,
    reject: "",
    mode: Mode::Quoted,
};

// Bash rereads `((...))` it cannot parse as arithmetic, such as text with a comment, as nested subshells.
pub(in super::super) static SPAN_ARITHMETIC: Span = Span {
    open: Some('('),
    close: Some(')'),
    reject: ";#}",
    mode: Mode::Arithmetic,
};

pub(in super::super) static SPAN_FOR_ARITHMETIC: Span = Span {
    open: Some('('),
    close: Some(')'),
    reject: "#}",
    mode: Mode::Arithmetic,
};

pub(super) static SPAN_BRACKET_ARITHMETIC: Span = Span {
    open: None,
    close: Some(']'),
    reject: ";|&<>()[\n'\"\\#",
    mode: Mode::Arithmetic,
};

pub(in super::super) static SPAN_SUBSCRIPT: Span = Span {
    open: Some('['),
    close: Some(']'),
    reject: "\"}",
    mode: Mode::Arithmetic,
};

pub(super) static SPAN_QUOTED_SUBSCRIPT: Span = Span {
    open: Some('['),
    close: Some(']'),
    reject: "\"",
    mode: Mode::Quoted,
};

// Dash splits an assignment subscript at blanks and operators, so Bash and Zsh assignments diverge.
pub(in super::super) static SPAN_ASSIGNMENT_SUBSCRIPT: Span = Span {
    open: Some('['),
    close: Some(']'),
    reject: " \t\n\r\u{0B}\u{0C};&|<>()",
    mode: Mode::Arithmetic,
};

// Single quotes are literal here in some shells and quoting in others.
pub(super) static SPAN_ARITHMETIC_QUOTE: Span = Span {
    open: None,
    close: Some('\''),
    reject: "()[];\"}",
    mode: Mode::Quoted,
};

pub(super) static SPAN_ARITHMETIC_DOUBLE: Span = Span {
    open: None,
    close: Some('"'),
    reject: "()[];}",
    mode: Mode::Quoted,
};

pub(in super::super) static SPAN_PARAMETER_QUOTE: Span = Span {
    open: None,
    close: Some('\''),
    reject: "\"}[]",
    mode: Mode::Quoted,
};
