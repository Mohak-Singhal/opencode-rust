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
    let has_range = range.is_some();
    let eol = get_eol(options, document_text);
    let tab_size = if options.tab_size == 0 {
        4
    } else {
        options.tab_size
    };
    let indent_value: String = if options.insert_spaces {
        " ".repeat(tab_size)
    } else {
        "\t".into()
    };

    let mut number_line_breaks: usize = 0;
    let mut indent_level: isize = 0;
    let mut scanner = create_scanner(format_text, false);
    let mut has_error = false;

    let new_lines_and_indent = |number_line_breaks: usize, indent_level: isize| -> String {
        let level = (initial_indent_level + indent_level).max(0) as usize;
        if number_line_breaks > 1 {
            return eol.repeat(number_line_breaks) + &indent_value.repeat(level);
        }
        eol.clone() + &indent_value.repeat(level)
    };

    let scan_next =
        |scanner: &mut Scanner, number_line_breaks: &mut usize, has_error: &mut bool| {
            let mut token = scanner.scan();
            *number_line_breaks = 0;
            while token == Trivia || token == LineBreakTrivia {
                if token == LineBreakTrivia && options.keep_lines {
                    *number_line_breaks += 1;
                } else if token == LineBreakTrivia {
                    *number_line_breaks = 1;
                }
                token = scanner.scan();
            }
            *has_error = token == Unknown || scanner.get_token_error() != ScanError::None;
            token
        };

    let mut edits: Vec<Edit> = Vec::new();
    let add_edit =
        |edits: &mut Vec<Edit>, has_error: bool, text: String, start: usize, end: usize| {
            let in_range = !has_range || (start < range_end && end > range_start);
            let current = document_text.get(start..end).unwrap_or("");
            if !has_error && in_range && current != text {
                edits.push(Edit {
                    offset: start,
                    length: end - start,
                    content: text,
                });
            }
        };

    let mut first_token = scan_next(&mut scanner, &mut number_line_breaks, &mut has_error);
    if options.keep_lines && number_line_breaks > 0 {
        add_edit(&mut edits, has_error, eol.repeat(number_line_breaks), 0, 0);
    }
    if first_token != EOF {
        let first_token_start = scanner.get_token_offset() + format_text_start;
        let initial_indent = indent_value.repeat(initial_indent_level.max(0) as usize);
        add_edit(
            &mut edits,
            has_error,
            initial_indent,
            format_text_start,
            first_token_start,
        );
    }
    while first_token != EOF {
        let mut first_token_end =
            scanner.get_token_offset() + scanner.get_token_length() + format_text_start;
        let mut second_token = scan_next(&mut scanner, &mut number_line_breaks, &mut has_error);
        let mut replace_content = String::new();
        let mut needs_line_break = false;
        while number_line_breaks == 0
            && (second_token == LineCommentTrivia || second_token == BlockCommentTrivia)
        {
            let comment_token_start = scanner.get_token_offset() + format_text_start;
            add_edit(
                &mut edits,
                has_error,
                " ".into(),
                first_token_end,
                comment_token_start,
            );
            first_token_end =
                scanner.get_token_offset() + scanner.get_token_length() + format_text_start;
            needs_line_break = second_token == LineCommentTrivia;
            replace_content = if needs_line_break {
                new_lines_and_indent(number_line_breaks, indent_level)
            } else {
                String::new()
            };
            second_token = scan_next(&mut scanner, &mut number_line_breaks, &mut has_error);
        }
        if second_token == CloseBraceToken {
            if first_token != OpenBraceToken {
                indent_level -= 1;
            }
            if (options.keep_lines && number_line_breaks > 0)
                || (!options.keep_lines && first_token != OpenBraceToken)
            {
                replace_content = new_lines_and_indent(number_line_breaks, indent_level);
            } else if options.keep_lines {
                replace_content = " ".into();
            }
        } else if second_token == CloseBracketToken {
            if first_token != OpenBracketToken {
                indent_level -= 1;
            }
            if (options.keep_lines && number_line_breaks > 0)
                || (!options.keep_lines && first_token != OpenBracketToken)
            {
                replace_content = new_lines_and_indent(number_line_breaks, indent_level);
            } else if options.keep_lines {
                replace_content = " ".into();
            }
        } else {
            match first_token {
                OpenBracketToken | OpenBraceToken => {
                    indent_level += 1;
                    if (options.keep_lines && number_line_breaks > 0) || !options.keep_lines {
                        replace_content = new_lines_and_indent(number_line_breaks, indent_level);
                    } else {
                        replace_content = " ".into();
                    }
                }
                CommaToken => {
                    if (options.keep_lines && number_line_breaks > 0) || !options.keep_lines {
                        replace_content = new_lines_and_indent(number_line_breaks, indent_level);
                    } else {
                        replace_content = " ".into();
                    }
                }
                LineCommentTrivia => {
                    replace_content = new_lines_and_indent(number_line_breaks, indent_level);
                }
                BlockCommentTrivia => {
                    if number_line_breaks > 0 {
                        replace_content = new_lines_and_indent(number_line_breaks, indent_level);
                    } else if !needs_line_break {
                        replace_content = " ".into();
                    }
                }
                ColonToken => {
                    if options.keep_lines && number_line_breaks > 0 {
                        replace_content = new_lines_and_indent(number_line_breaks, indent_level);
                    } else if !needs_line_break {
                        replace_content = " ".into();
                    }
                }
                StringLiteral => {
                    if options.keep_lines && number_line_breaks > 0 {
                        replace_content = new_lines_and_indent(number_line_breaks, indent_level);
                    } else if second_token == ColonToken && !needs_line_break {
                        replace_content = String::new();
                    }
                }
                NullKeyword | TrueKeyword | FalseKeyword | NumericLiteral | CloseBraceToken
                | CloseBracketToken => {
                    if options.keep_lines && number_line_breaks > 0 {
                        replace_content = new_lines_and_indent(number_line_breaks, indent_level);
                    } else if (second_token == LineCommentTrivia
                        || second_token == BlockCommentTrivia)
                        && !needs_line_break
                    {
                        replace_content = " ".into();
                    } else if second_token != CommaToken && second_token != EOF {
                        has_error = true;
                    }
                }
                Unknown => has_error = true,
                _ => {}
            }
            if number_line_breaks > 0
                && (second_token == LineCommentTrivia || second_token == BlockCommentTrivia)
            {
                replace_content = new_lines_and_indent(number_line_breaks, indent_level);
            }
        }
        if second_token == EOF {
            if options.keep_lines && number_line_breaks > 0 {
                replace_content = new_lines_and_indent(number_line_breaks, indent_level);
            } else {
                replace_content = if options.insert_final_newline {
                    eol.clone()
                } else {
                    String::new()
                };
            }
        }
        let second_token_start = scanner.get_token_offset() + format_text_start;
        add_edit(
            &mut edits,
            has_error,
            replace_content,
            first_token_end,
            second_token_start,
        );
        first_token = second_token;
    }
    edits
}

// ---------------------------------------------------------------------------
// Edit
