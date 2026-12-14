//! ANSI-C `$'...'` quotes.

use super::super::{BashContext, BashText, RE_ARITH_QUOTE_REJECT, RE_DOLLAR_QUOTE_POSIX};
use crate::shell::scan::{CmdRef, Dialect, Input, O, OpaqueReason, R, test};

use super::{SPAN_ARITHMETIC_QUOTE, bash_append, scan_bash_span};

/// A `$'...'` ANSI-C quote in a word.
pub(super) fn scan_ansi_quote_word(
    input: &Input,
    index: usize,
    ctx: &mut BashContext,
    text: Option<&mut BashText>,
) -> R<usize> {
    let (value, quote_end) = bash_ansi_quote(input, index + 1, ctx.dialect, true)?;
    let first_quote = input
        .index_of_char('\'', index + 2)
        .map_or(-1, |v| v as isize);
    // Dash does not support $'...' and closes the single-quoted span at the first `'`, even after `\`.
    if quote_end as isize != first_quote
        && ((ctx.dialect != Dialect::Bash && index >= 2 && input.is(index - 2, '$'))
            || (ctx.dialect == Dialect::Posix
                && (input
                    .index_of_char('\'', (first_quote + 1) as usize)
                    .map_or(-1, |v| v as isize)
                    < quote_end as isize
                    || test(
                        &RE_DOLLAR_QUOTE_POSIX,
                        input.slice_from((first_quote + 1) as usize),
                    ))))
    {
        return Err(O::UnterminatedQuote);
    }
    if let Some(text) = text {
        bash_append(text, &value);
    }
    Ok(quote_end)
}

/// A `$'...'` ANSI-C quote inside arithmetic, then the rest of the arithmetic quote span.
pub(super) fn scan_ansi_quote_arithmetic(
    input: &Input,
    index: usize,
    depth: usize,
    ctx: &mut BashContext,
    commands: &mut Vec<CmdRef>,
    allow_bracket: bool,
    mut text: Option<&mut BashText>,
) -> R<usize> {
    let quote = bash_ansi_quote(input, index + 1, ctx.dialect, true);
    let first = input.index_of_char('\'', index + 2);
    match quote {
        Ok((value, end)) if Some(end) == first && !test(&RE_ARITH_QUOTE_REJECT, &value) => {
            if let Some(text) = text.as_deref_mut() {
                bash_append(text, &value);
            }
        }
        _ => return Err(O::InvalidStructure),
    }
    scan_bash_span(
        input,
        index + 2,
        depth,
        ctx,
        commands,
        &SPAN_ARITHMETIC_QUOTE,
        allow_bracket,
        text,
    )
}

fn ansi_escape(c: char) -> Option<char> {
    Some(match c {
        'a' => '\x07',
        'b' => '\x08',
        'e' | 'E' => '\x1b',
        'f' => '\x0c',
        'n' => '\n',
        'r' => '\r',
        't' => '\t',
        'v' => '\x0b',
        '\\' => '\\',
        '\'' => '\'',
        '"' => '"',
        '?' => '?',
        _ => return None,
    })
}

/// `bashAnsiQuote`: the value of a `$'...'` word opened at `start`, and the index of its closing quote.
pub(in super::super) fn bash_ansi_quote(
    input: &Input,
    start: usize,
    dialect: Dialect,
    allow_unicode: bool,
) -> Result<(String, usize), OpaqueReason> {
    let mut value = String::new();
    let mut index = start + 1;
    while index < input.len() {
        let c = input.chars[index];
        if c == '\'' {
            return Ok((value, index));
        }
        if c != '\\' {
            value.push(c);
            index += 1;
            continue;
        }
        index += 1;
        let Some(escaped) = input.at(index) else {
            break;
        };
        if let Some(replacement) = ansi_escape(escaped) {
            value.push(replacement);
            index += 1;
            continue;
        }
        let octal = ('0'..='7').contains(&escaped);
        let digits: String = if escaped == 'x' {
            input
                .slice(index + 1, index + 3)
                .chars()
                .take_while(char::is_ascii_hexdigit)
                .collect()
        } else if allow_unicode && escaped == 'u' {
            input
                .slice(index + 1, index + 5)
                .chars()
                .take_while(char::is_ascii_hexdigit)
                .collect()
        } else if allow_unicode && escaped == 'U' {
            input
                .slice(index + 1, index + 9)
                .chars()
                .take_while(char::is_ascii_hexdigit)
                .collect()
        } else if octal {
            input
                .slice(index, index + 3)
                .chars()
                .take_while(|c| ('0'..='7').contains(c))
                .collect()
        } else {
            String::new()
        };
        if !digits.is_empty() {
            let point = u32::from_str_radix(&digits, if octal { 8 } else { 16 }).unwrap_or(0);
            let Some(decoded) = char::from_u32(point).filter(|_| point != 0) else {
                return Err(OpaqueReason::UnsupportedEscape);
            };
            value.push(decoded);
            index += digits.chars().count() - usize::from(octal);
            index += 1;
            continue;
        }
        // Bash keeps the backslash of an unknown escape and Zsh drops it, so Posix, which covers both, can't know the
        // value. Bash 3.2 and 5 decode \c control escapes differently, and \u or \U stay rejected where Unicode is.
        // Zsh reads \C and \M as key escapes, and \x, \u or \U without digits as NUL.
        if dialect == Dialect::Posix
            || (dialect == Dialect::Bash
                && (escaped == 'c' || (!allow_unicode && matches!(escaped, 'u' | 'U'))))
            || (dialect == Dialect::Zsh && matches!(escaped, 'C' | 'M' | 'x' | 'u' | 'U'))
        {
            return Err(OpaqueReason::UnsupportedEscape);
        }
        if dialect == Dialect::Bash {
            value.push('\\');
        }
        value.push(escaped);
        index += 1;
    }
    Err(OpaqueReason::UnterminatedQuote)
}
