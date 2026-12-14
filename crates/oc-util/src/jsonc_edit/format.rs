//! Whitespace-preserving JSONC formatting.

use super::scanner::{ScanError, Scanner, SyntaxKind, create_scanner};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub offset: usize,
    pub length: usize,
    pub content: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    pub offset: usize,
    pub length: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormattingOptions {
    /// `0` behaves like upstream's falsy `tabSize` (defaults to 4).
    pub tab_size: usize,
    pub insert_spaces: bool,
    pub eol: Option<String>,
    pub insert_final_newline: bool,
    pub keep_lines: bool,
}

impl Default for FormattingOptions {
    /// `{ tabSize: 2, insertSpaces: true }`, the options opencode passes.
    fn default() -> Self {
        FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            eol: None,
            insert_final_newline: false,
            keep_lines: false,
        }
    }
}

pub(super) fn is_eol(text: &str, offset: usize) -> bool {
    matches!(text.as_bytes().get(offset), Some(b'\r') | Some(b'\n'))
}

fn compute_indent_level(content: &str, options: &FormattingOptions) -> usize {
    let tab_size = if options.tab_size == 0 {
        4
    } else {
        options.tab_size
    };
    let mut n = 0;
    for b in content.bytes() {
        match b {
            b' ' => n += 1,
            b'\t' => n += tab_size,
            _ => break,
        }
    }
    n / tab_size
}

fn get_eol(options: &FormattingOptions, text: &str) -> String {
    let bytes = text.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        if *b == b'\r' {
            if bytes.get(i + 1) == Some(&b'\n') {
                return "\r\n".into();
            }
            return "\r".into();
        } else if *b == b'\n' {
            return "\n".into();
        }
    }
    options
        .eol
        .clone()
        .filter(|e| !e.is_empty())
        .unwrap_or_else(|| "\n".into())
}

/// `format(documentText, range, options)`: edit operations to format the
/// document (or the lines touching `range`).
pub fn format(document_text: &str, range: Option<Range>, options: &FormattingOptions) -> Vec<Edit> {
    use SyntaxKind::*;
    let (initial_indent_level, format_text, format_text_start, range_start, range_end);
    if let Some(range) = range {
        range_start = range.offset;
        range_end = range_start + range.length;
        let mut fts = range_start;
        while fts > 0 && !is_eol(document_text, fts - 1) {
            fts -= 1;
        }
        let mut end_offset = range_end;
        while end_offset < document_text.len() && !is_eol(document_text, end_offset) {
            end_offset += 1;
        }
        format_text_start = fts;
        format_text =
            &document_text[fts.min(document_text.len())..end_offset.min(document_text.len())];
        initial_indent_level = compute_indent_level(format_text, options) as isize;
    } else {
        format_text = document_text;
        initial_indent_level = 0;
        format_text_start = 0;
        range_start = 0;
        range_end = document_text.len();
    }
    let tab_size = if options.tab_size == 0 {
        4
    } else {
        options.tab_size
    };
    let mut formatter = Formatter {
        options,
        document_text,
        has_range: range.is_some(),
        range_start,
        range_end,
        eol: get_eol(options, document_text),
        indent_value: if options.insert_spaces {
            " ".repeat(tab_size)
        } else {
            "\t".into()
        },
        initial_indent_level,
        format_text_start,
        scanner: create_scanner(format_text, false),
        number_line_breaks: 0,
        indent_level: 0,
        has_error: false,
        edits: Vec::new(),
    };

    let mut first_token = formatter.scan_next();
    if options.keep_lines && formatter.number_line_breaks > 0 {
        let breaks = formatter.eol.repeat(formatter.number_line_breaks);
        formatter.add_edit(breaks, 0, 0);
    }
    if first_token != EOF {
        let first_token_start = formatter.scanner.get_token_offset() + format_text_start;
        let initial_indent = formatter
            .indent_value
            .repeat(initial_indent_level.max(0) as usize);
        formatter.add_edit(initial_indent, format_text_start, first_token_start);
    }
    while first_token != EOF {
        first_token = formatter.format_gap(first_token);
    }
    formatter.edits
}

/// State of one [`format`] run: the scanner over the text being formatted and the edits so far.
struct Formatter<'a> {
    options: &'a FormattingOptions,
    document_text: &'a str,
    has_range: bool,
    range_start: usize,
    range_end: usize,
    eol: String,
    indent_value: String,
    initial_indent_level: isize,
    format_text_start: usize,
    scanner: Scanner<'a>,
    number_line_breaks: usize,
    indent_level: isize,
    has_error: bool,
    edits: Vec<Edit>,
}

impl Formatter<'_> {
    fn new_lines_and_indent(&self) -> String {
        let level = (self.initial_indent_level + self.indent_level).max(0) as usize;
        if self.number_line_breaks > 1 {
            return self.eol.repeat(self.number_line_breaks) + &self.indent_value.repeat(level);
        }
        self.eol.clone() + &self.indent_value.repeat(level)
    }

    /// The next non-trivia token, counting the line breaks skipped before it.
    fn scan_next(&mut self) -> SyntaxKind {
        use SyntaxKind::*;
        let mut token = self.scanner.scan();
        self.number_line_breaks = 0;
        while token == Trivia || token == LineBreakTrivia {
            if token == LineBreakTrivia && self.options.keep_lines {
                self.number_line_breaks += 1;
            } else if token == LineBreakTrivia {
                self.number_line_breaks = 1;
            }
            token = self.scanner.scan();
        }
        self.has_error = token == Unknown || self.scanner.get_token_error() != ScanError::None;
        token
    }

    fn add_edit(&mut self, text: String, start: usize, end: usize) {
        let in_range = !self.has_range || (start < self.range_end && end > self.range_start);
        let current = self.document_text.get(start..end).unwrap_or("");
        if !self.has_error && in_range && current != text {
            self.edits.push(Edit {
                offset: start,
                length: end - start,
                content: text,
            });
        }
    }

    /// Formats the gap between `first_token` and the next token; returns that next token.
    fn format_gap(&mut self, first_token: SyntaxKind) -> SyntaxKind {
        use SyntaxKind::*;
        let mut first_token_end = self.scanner.get_token_offset()
            + self.scanner.get_token_length()
            + self.format_text_start;
        let mut second_token = self.scan_next();
        let mut replace_content = String::new();
        let mut needs_line_break = false;
        while self.number_line_breaks == 0
            && (second_token == LineCommentTrivia || second_token == BlockCommentTrivia)
        {
            let comment_token_start = self.scanner.get_token_offset() + self.format_text_start;
            self.add_edit(" ".into(), first_token_end, comment_token_start);
            first_token_end = self.scanner.get_token_offset()
                + self.scanner.get_token_length()
                + self.format_text_start;
            needs_line_break = second_token == LineCommentTrivia;
            replace_content = if needs_line_break {
                self.new_lines_and_indent()
            } else {
                String::new()
            };
            second_token = self.scan_next();
        }
        if second_token == CloseBraceToken {
            replace_content =
                self.content_before_close(first_token, OpenBraceToken, replace_content);
        } else if second_token == CloseBracketToken {
            replace_content =
                self.content_before_close(first_token, OpenBracketToken, replace_content);
        } else {
            replace_content = self.content_after_token(
                first_token,
                second_token,
                needs_line_break,
                replace_content,
            );
            if self.number_line_breaks > 0
                && (second_token == LineCommentTrivia || second_token == BlockCommentTrivia)
            {
                replace_content = self.new_lines_and_indent();
            }
        }
        if second_token == EOF {
            if self.options.keep_lines && self.number_line_breaks > 0 {
                replace_content = self.new_lines_and_indent();
            } else {
                replace_content = if self.options.insert_final_newline {
                    self.eol.clone()
                } else {
                    String::new()
                };
            }
        }
        let second_token_start = self.scanner.get_token_offset() + self.format_text_start;
        self.add_edit(replace_content, first_token_end, second_token_start);
        second_token
    }

    /// Whitespace before a closing `}` or `]`; `open` is the matching opener (an empty body stays tight).
    fn content_before_close(
        &mut self,
        first_token: SyntaxKind,
        open: SyntaxKind,
        mut replace_content: String,
    ) -> String {
        if first_token != open {
            self.indent_level -= 1;
        }
        if (self.options.keep_lines && self.number_line_breaks > 0)
            || (!self.options.keep_lines && first_token != open)
        {
            replace_content = self.new_lines_and_indent();
        } else if self.options.keep_lines {
            replace_content = " ".into();
        }
        replace_content
    }

    /// Whitespace after `first_token` when the next token is not a closing bracket.
    fn content_after_token(
        &mut self,
        first_token: SyntaxKind,
        second_token: SyntaxKind,
        needs_line_break: bool,
        mut replace_content: String,
    ) -> String {
        use SyntaxKind::*;
        let keep_lines = self.options.keep_lines;
        let breaks = self.number_line_breaks;
        match first_token {
            OpenBracketToken | OpenBraceToken => {
                self.indent_level += 1;
                if (keep_lines && breaks > 0) || !keep_lines {
                    replace_content = self.new_lines_and_indent();
                } else {
                    replace_content = " ".into();
                }
            }
            CommaToken => {
                if (keep_lines && breaks > 0) || !keep_lines {
                    replace_content = self.new_lines_and_indent();
                } else {
                    replace_content = " ".into();
                }
            }
            LineCommentTrivia => {
                replace_content = self.new_lines_and_indent();
            }
            BlockCommentTrivia => {
                if breaks > 0 {
                    replace_content = self.new_lines_and_indent();
                } else if !needs_line_break {
                    replace_content = " ".into();
                }
            }
            ColonToken => {
                if keep_lines && breaks > 0 {
                    replace_content = self.new_lines_and_indent();
                } else if !needs_line_break {
                    replace_content = " ".into();
                }
            }
            StringLiteral => {
                if keep_lines && breaks > 0 {
                    replace_content = self.new_lines_and_indent();
                } else if second_token == ColonToken && !needs_line_break {
                    replace_content = String::new();
                }
            }
            NullKeyword | TrueKeyword | FalseKeyword | NumericLiteral | CloseBraceToken
            | CloseBracketToken => {
                if keep_lines && breaks > 0 {
                    replace_content = self.new_lines_and_indent();
                } else if (second_token == LineCommentTrivia || second_token == BlockCommentTrivia)
                    && !needs_line_break
                {
                    replace_content = " ".into();
                } else if second_token != CommaToken && second_token != EOF {
                    self.has_error = true;
                }
            }
            Unknown => self.has_error = true,
            _ => {}
        }
        replace_content
    }
}

// ---------------------------------------------------------------------------
// Edit
