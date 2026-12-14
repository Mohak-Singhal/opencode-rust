//! Word-unit scanning: quoting modes and spans, `$`/backtick substitutions, arithmetic, and ANSI-C
//! `$'...'` quotes.

use super::list::scan_bash;
use super::{BashContext, BashText, Close, ZSH_SUBSCRIPT_RE};
use crate::shell::scan::{CmdRef, Dialect, Input, MAX_SUBSTITUTION_DEPTH, O, R};

mod ansi;
mod span;
mod substitution;

pub(super) use self::ansi::bash_ansi_quote;
use self::ansi::{scan_ansi_quote_arithmetic, scan_ansi_quote_word};
pub(super) use self::span::{
    ListMode, Mode, SPAN_ARITHMETIC, SPAN_ASSIGNMENT_SUBSCRIPT, SPAN_DOUBLE, SPAN_FOR_ARITHMETIC,
    SPAN_HEREDOC, SPAN_PARAMETER_QUOTE, SPAN_SUBSCRIPT, Span,
};
use self::span::{
    SPAN_ARITHMETIC_DOUBLE, SPAN_ARITHMETIC_QUOTE, SPAN_BRACKET_ARITHMETIC, SPAN_QUOTED_SUBSCRIPT,
};
pub(super) use self::substitution::{
    bash_evaluates_expansion, scan_bash_arithmetic, scan_bash_subscript,
};
use self::substitution::{
    scan_bash_dollar_or_backtick, scan_double_dollar, scan_zsh_subscript, zsh_evaluates,
};

pub(super) fn bash_append(text: &mut BashText, value: &str) {
    text.word.push_str(value);
    text.literal.push_str(value);
}

pub(super) fn bash_append_char(text: &mut BashText, value: char) {
    text.word.push(value);
    text.literal.push(value);
}

// Scans one quoting or expansion unit at index into commands, appending its text when given a sink.
// Returns the unit's last index, or None when the character is ordinary text.
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_bash_unit(
    input: &Input,
    index: usize,
    depth: usize,
    ctx: &mut BashContext,
    commands: &mut Vec<CmdRef>,
    mode: Mode,
    allow_bracket: bool,
    mut text: Option<&mut BashText>,
) -> R<Option<usize>> {
    let c = input.chars[index];
    let next = input.at(index + 1).unwrap_or('\0');
    if c == '\\' {
        if mode == Mode::Quoted && !"$`\"\\\n".contains(next) {
            return Ok(None);
        }
        if let Some(text) = text.as_deref_mut() {
            if next != '\n' {
                bash_append(text, input.slice(index + 1, index + 2));
            }
        }
        return Ok(Some(index + 1));
    }
    if c == '$' && ctx.dialect != Dialect::Bash && zsh_evaluates(input, index) {
        return Err(O::DynamicExecution);
    }
    if c == '$'
        && ctx.dialect != Dialect::Bash
        && (mode == Mode::Word || mode == Mode::Quoted)
        && let Some(n) = input.sticky(&ZSH_SUBSCRIPT_RE, index)
    {
        return scan_zsh_subscript(input, index, n, depth, ctx, commands, mode, text).map(Some);
    }
    let opener: Option<&str> = if c == '$' {
        bash_operator(input, index, &["$$", "$((", "$(", "${", "$[", "$'", "$\""])?
    } else if mode == Mode::Word && (c == '<' || c == '>') {
        bash_operator(input, index, if c == '<' { &["<("] } else { &[">("] })?
    } else {
        None
    };
    if opener == Some("$$") {
        return scan_double_dollar(input, index, text).map(Some);
    }
    if mode == Mode::Word && opener == Some("$'") {
        return scan_ansi_quote_word(input, index, ctx, text).map(Some);
    }
    if mode == Mode::Arithmetic && opener == Some("$'") {
        return scan_ansi_quote_arithmetic(input, index, depth, ctx, commands, allow_bracket, text)
            .map(Some);
    }
    if mode == Mode::Word && c == '\'' {
        let Some(end) = input.index_of_char('\'', index + 1) else {
            return Err(O::UnterminatedQuote);
        };
        if let Some(text) = text.as_deref_mut() {
            bash_append(text, input.slice(index + 1, end));
        }
        return Ok(Some(end));
    }
    if mode == Mode::Arithmetic && c == '\'' {
        return scan_bash_span(
            input,
            index + 1,
            depth,
            ctx,
            commands,
            &SPAN_ARITHMETIC_QUOTE,
            allow_bracket,
            text,
        )
        .map(Some);
    }
    if mode == Mode::Word && opener == Some("$\"") {
        return scan_bash_span(
            input,
            index + 2,
            depth,
            ctx,
            commands,
            &SPAN_DOUBLE,
            allow_bracket,
            text,
        )
        .map(Some);
    }
    if mode != Mode::Quoted && c == '"' {
        let span = if mode == Mode::Arithmetic {
            &SPAN_ARITHMETIC_DOUBLE
        } else {
            &SPAN_DOUBLE
        };
        return scan_bash_span(
            input,
            index + 1,
            depth,
            ctx,
            commands,
            span,
            allow_bracket,
            text,
        )
        .map(Some);
    }
    let end = if opener == Some("<(") || opener == Some(">(") {
        Some(scan_bash_nested(
            input,
            index + 2,
            depth,
            ctx,
            commands,
            Close::Paren,
            None,
        )?)
    } else if (opener.is_some() && opener != Some("$'") && opener != Some("$\"")) || c == '`' {
        Some(scan_bash_dollar_or_backtick(
            input,
            index,
            depth,
            ctx,
            commands,
            mode != Mode::Word,
            allow_bracket,
            text.as_deref_mut(),
        )?)
    } else {
        None
    };
    if end.is_none() && c == '$' && (next.is_ascii_alphanumeric() || "_@*#?$!-".contains(next)) {
        if let Some(text) = text.as_deref_mut() {
            text.word.push('$');
        }
        return Ok(Some(index));
    }
    if let (Some(text), Some(end)) = (text, end) {
        text.word.push_str(input.slice(index, end + 1));
    }
    Ok(end)
}

// Scans to the span's unnested close character and returns its index; a span without one runs to the end.
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_bash_span(
    input: &Input,
    start: usize,
    depth: usize,
    ctx: &mut BashContext,
    commands: &mut Vec<CmdRef>,
    span: &Span,
    allow_bracket: bool,
    mut text: Option<&mut BashText>,
) -> R<usize> {
    let mut nesting: usize = 0;
    let len = input.len();
    let mut index = start as isize - 1;
    loop {
        index += 1;
        if index as usize >= len {
            break;
        }
        let i = index as usize;
        ctx.remaining -= 1;
        if ctx.remaining < 0 {
            return Err(O::InvalidStructure);
        }
        let c = input.chars[i];
        if Some(c) == span.close && nesting == 0 {
            return Ok(i);
        }
        // A `#` after a digit is a base prefix, and after `$` the parameter $#.
        if span.reject.contains(c)
            && !(c == '#'
                && input
                    .ati(i as isize - 1)
                    .is_some_and(|p| p.is_ascii_digit() || p == '$'))
        {
            return Err(O::InvalidStructure);
        }
        if Some(c) == span.open {
            nesting += 1;
            if nesting + depth > MAX_SUBSTITUTION_DEPTH {
                return Err(O::InvalidStructure);
            }
        }
        if Some(c) == span.close {
            nesting = nesting.wrapping_sub(1);
        }
        let unit = if Some(c) == span.open || Some(c) == span.close {
            None
        } else {
            scan_bash_unit(
                input,
                i,
                depth,
                ctx,
                commands,
                span.mode,
                allow_bracket,
                text.as_deref_mut(),
            )?
        };
        if let Some(unit) = unit {
            index = unit as isize;
        } else if c == '\\' && (input.at(i + 1) == span.open || input.at(i + 1) == span.close) {
            if let Some(text) = text.as_deref_mut() {
                bash_append(text, input.slice(i, i + 2));
            }
            index += 1;
        } else if let Some(text) = text.as_deref_mut() {
            bash_append_char(text, c);
        }
    }
    if span.close.is_some() {
        Err(O::UnterminatedQuote)
    } else {
        Ok(len)
    }
}

// Scans a nested list such as a command or process substitution and returns its closing index.
pub(super) fn scan_bash_nested(
    input: &Input,
    start: usize,
    depth: usize,
    ctx: &mut BashContext,
    commands: &mut Vec<CmdRef>,
    close: Close,
    text: Option<&mut BashText>,
) -> R<usize> {
    let (nested, end) = scan_bash(input, start, depth + 1, ctx, Some(close), None, text)?;
    commands.extend(nested);
    Ok(end)
}

// Returns the first listed operator at index. Shells disagree about operators split by line continuations.
pub(super) fn bash_operator(
    input: &Input,
    index: usize,
    operators: &[&'static str],
) -> R<Option<&'static str>> {
    let mut text = String::new();
    let mut count = 0;
    let mut cursor = index;
    while count < 3 && cursor < input.len() {
        if input.starts_with("\\\n", cursor) {
            cursor += 1;
        } else {
            text.push(input.chars[cursor]);
            count += 1;
        }
        cursor += 1;
    }
    let operator = operators
        .iter()
        .copied()
        .find(|candidate| text.starts_with(candidate));
    if let Some(operator) = operator {
        if !input.starts_with(operator, index) {
            return Err(O::InvalidStructure);
        }
    }
    Ok(operator)
}
