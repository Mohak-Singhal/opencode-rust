//! Heredoc delimiters and bodies, read after the newline that ends their command.

use super::unit::{SPAN_HEREDOC, bash_ansi_quote, bash_evaluates_expansion, scan_bash_span};
use super::{BashContext, BashHeredoc, BashState, BashText, Evaluation};
use crate::shell::scan::{Dialect, Input, O, R, js_trim, utf16_len};

// Reads the pending heredoc bodies after the newline at index and returns the last index they cover.
pub(super) fn read_bash_heredocs(
    input: &Input,
    state: &mut BashState,
    index: usize,
    depth: usize,
    ctx: &mut BashContext,
) -> R<isize> {
    let mut end = index;
    let heredocs: Vec<BashHeredoc> = state.heredocs.borrow_mut().drain(..).collect();
    for heredoc in heredocs {
        let Some((source, body_end)) = bash_heredoc(input, end + 1, &heredoc) else {
            return Err(O::Heredoc);
        };
        if let Some(command) = &heredoc.command {
            command.borrow_mut().resource =
                js_trim(input.slice(heredoc.start.unwrap_or(0), body_end)).to_string();
        }
        let mut text = if heredoc.quoted {
            BashText {
                word: source.clone(),
                literal: source.clone(),
                output: String::new(),
            }
        } else {
            BashText::default()
        };
        if !heredoc.quoted {
            let body = Input::new(&source);
            scan_bash_span(
                &body,
                0,
                depth,
                ctx,
                &mut state.commands,
                &SPAN_HEREDOC,
                true,
                Some(&mut text),
            )?;
        }
        if heredoc.binding == Some(true) {
            bash_evaluates_expansion(&text, Evaluation::Deferred, ctx);
        }
        end = body_end;
    }
    Ok(end as isize)
}

// Whether a construct read as one unit holds a newline token that would start pending heredoc bodies.
pub(super) fn bash_crosses_heredoc(
    state: &BashState,
    input: &Input,
    start: usize,
    end: usize,
) -> bool {
    !state.heredocs.borrow().is_empty() && input.slice(start, end).contains('\n')
}

pub(super) fn bash_heredoc_delimiter(
    input: &Input,
    start: usize,
    tabs: bool,
    dialect: Dialect,
) -> Option<BashHeredoc> {
    let mut delimiter = String::new();
    let mut dash_delimiter: Option<String> = None;
    let mut quoted = false;
    let mut quote: Option<char> = None;
    let mut end = start;
    let mut started = false;
    let make =
        |delimiter: String, dash_delimiter: Option<String>, quoted: bool, end: usize| BashHeredoc {
            delimiter,
            dash_delimiter,
            quoted,
            tabs,
            binding: None,
            owned: false,
            command: None,
            start: None,
            end,
        };
    let mut index = start;
    while index < input.len() {
        let c = input.chars[index];
        if !started && (c == ' ' || c == '\t') {
            index += 1;
            continue;
        }
        if !started && c == '#' {
            return None;
        }
        if quote.is_none() && " \t\n;&|()<>".contains(c) {
            return if started {
                Some(make(delimiter, dash_delimiter, quoted, end))
            } else {
                None
            };
        }
        if quote.is_none() && c == '$' && input.starts_with("\\\n", index + 1) {
            return None;
        }
        // Dash retains $ in $'...' heredoc delimiters while Bash and Zsh strip $.
        if quote.is_none() && input.starts_with("$'", index) {
            let (value, literal_end) = bash_ansi_quote(input, index + 1, dialect, false).ok()?;
            if Some(literal_end) != input.index_of_char('\'', index + 2) {
                return None;
            }
            let base = dash_delimiter.take().unwrap_or_else(|| delimiter.clone());
            dash_delimiter = Some(format!("{base}${}", input.slice(index + 2, literal_end)));
            delimiter.push_str(&value);
            quoted = true;
            started = true;
            index = literal_end;
            end = index;
            index += 1;
            continue;
        }
        // Bash strips $ from $"..." heredoc delimiters while Zsh and Dash retain $.
        if quote.is_none() && input.starts_with("$\"", index) {
            return None;
        }
        if Some(c) == quote {
            quote = None;
            end = index;
            index += 1;
            continue;
        }
        if c == '\\' && quote != Some('\'') {
            let next = input.at(index + 1)?;
            if next == '\n' {
                index += 2;
                continue;
            }
            // Double quotes only remove escapes for shell-special characters.
            if quote.is_none() || "$`\"\\".contains(next) {
                quoted = true;
                started = true;
                index += 1;
                let escaped = input.chars[index];
                if let Some(dash) = dash_delimiter.as_mut() {
                    dash.push(escaped);
                }
                delimiter.push(escaped);
                end = index;
                index += 1;
                continue;
            }
        }
        if quote.is_none() && (c == '\'' || c == '"') {
            quote = Some(c);
            quoted = true;
            started = true;
            end = index;
            index += 1;
            continue;
        }
        if let Some(dash) = dash_delimiter.as_mut() {
            dash.push(c);
        }
        delimiter.push(c);
        started = true;
        end = index;
        index += 1;
    }
    if started && quote.is_none() {
        Some(make(delimiter, dash_delimiter, quoted, end))
    } else {
        None
    }
}

fn bash_heredoc(input: &Input, start: usize, delimiter: &BashHeredoc) -> Option<(String, usize)> {
    let body_start = start;
    let mut start = start;
    let mut line_start = start;
    let mut line = String::new();
    // Backslashes ending the joined line; an odd count continues it.
    let mut backslashes: usize = 0;
    let len = input.len();
    let max_length = utf16_len(&delimiter.delimiter)
        .max(delimiter.dash_delimiter.as_deref().map_or(0, utf16_len));
    let mut index = start;
    while index <= len {
        if index < len && input.chars[index] != '\n' {
            index += 1;
            continue;
        }
        let raw = input.slice(start, index);
        let text = if delimiter.tabs && start == line_start {
            raw.trim_start_matches('\t')
        } else {
            raw
        };
        let text_chars: Vec<char> = text.chars().collect();
        let mut run = 0;
        while run < text_chars.len() && text_chars[text_chars.len() - 1 - run] == '\\' {
            run += 1;
        }
        backslashes = if run == text_chars.len() {
            backslashes + run
        } else {
            run
        };
        let continued = !delimiter.quoted && backslashes % 2 == 1 && index < len;
        // Joined lines only grow, so text past the delimiter's length cannot change the comparison.
        if utf16_len(&line) <= max_length {
            if continued {
                line.extend(&text_chars[..text_chars.len() - 1]);
            } else {
                line.push_str(text);
            }
        }
        if continued {
            backslashes -= 1;
            start = index + 1;
            index += 1;
            continue;
        }
        if delimiter.dash_delimiter.as_deref() == Some(line.as_str()) {
            return None;
        }
        if line == delimiter.delimiter {
            // Dash does not join backslash-continued delimiter lines; fail closed if a physical delimiter follows.
            if start > line_start && input.includes(&delimiter.delimiter, index + 1) {
                return None;
            }
            return Some((input.slice(body_start, line_start).to_string(), index));
        }
        line.clear();
        backslashes = 0;
        start = index + 1;
        line_start = start;
        index += 1;
    }
    None
}
