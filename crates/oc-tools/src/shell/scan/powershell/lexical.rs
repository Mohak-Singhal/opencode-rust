//! Lexical helpers for the PowerShell scanner: backtick escapes, braced variables, `$(...)`
//! sub-expressions, stop-parsing tokens, here-strings, and redirects.

use super::{
    Budget, Hash, POWERSHELL_HERE_HEADER_RE, POWERSHELL_UNICODE_ESCAPE_RE, RE_PS_REDIRECT, Skipped,
    ps_escape_char, scan_powershell_list, skip,
};
use crate::shell::scan::{Command, Input, O, R, test};

pub(super) fn powershell_escape(
    input: &Input,
    start: usize,
    line_continuation: bool,
    skipped: Option<&Skipped>,
) -> Option<(String, usize)> {
    let mut next = start + 1;
    while skip(skipped, next) {
        next += 1;
    }
    let c = input.at(next)?;
    if c == '\r' || c == '\n' {
        let crlf = line_continuation && c == '\r' && input.is(next + 1, '\n');
        return Some((
            if crlf {
                "\r\n".to_string()
            } else {
                c.to_string()
            },
            next + usize::from(crlf),
        ));
    }
    if c == 'u' && input.is(next + 1, '{') {
        let caps = input.sticky_caps(&POWERSHELL_UNICODE_ESCAPE_RE, next)?;
        let digits = caps[1].as_deref()?;
        let point = u32::from_str_radix(digits, 16).ok()?;
        if point > 0x10ffff {
            return None;
        }
        let whole = caps[0].as_deref()?.chars().count();
        return Some((
            char::from_u32(point).unwrap_or('\u{FFFD}').to_string(),
            next + whole - 1,
        ));
    }
    Some((ps_escape_char(c).unwrap_or(c).to_string(), next))
}

pub(super) fn powershell_braced_variable(
    input: &Input,
    start: usize,
    skipped: Option<&Skipped>,
) -> Option<usize> {
    let mut index = start + 2;
    while index < input.len() {
        if skip(skipped, index) {
            index += 1;
            continue;
        }
        if input.chars[index] == '`' {
            let (_, end) = powershell_escape(input, index, false, skipped)?;
            index = end + 1;
            continue;
        }
        if input.chars[index] == '}' {
            return if index > start + 2 { Some(index) } else { None };
        }
        index += 1;
    }
    None
}

pub(super) fn powershell_sub_expression(
    input: &Input,
    start: usize,
    here_string: bool,
    budget: &mut Budget,
    skipped: Option<&Skipped>,
) -> Option<(Skipped, Option<usize>)> {
    let mut next_skipped: Skipped = skipped.cloned().unwrap_or_default();
    let mut depth: i64 = 1;
    let mut raw_end: Option<usize> = None;
    let mut index = start;
    while index < input.len() {
        budget.remaining -= 1;
        if budget.remaining < 0 {
            return None;
        }
        if next_skipped.contains(&index) {
            index += 1;
            continue;
        }
        let c = input.chars[index];
        if c == '(' {
            depth += 1;
        } else if c == ')' {
            depth -= 1;
            if depth == 0 && raw_end.is_none() {
                raw_end = Some(index);
            }
        } else if !here_string && (c == '"' || c == '`') {
            let mut next = index + 1;
            while next_skipped.contains(&next) {
                next += 1;
            }
            if input.is(next, '"') {
                next_skipped.insert(index);
                index = next;
            }
        }
        index += 1;
    }
    Some((next_skipped, raw_end))
}

pub(super) fn powershell_stop_parsing(
    input: &Input,
    start: usize,
    skipped: Option<&Skipped>,
) -> usize {
    let mut quoted = false;
    for index in start..input.len() {
        if skip(skipped, index) {
            continue;
        }
        let c = input.chars[index];
        if c == '"' {
            quoted = !quoted;
        }
        if c == '\r'
            || c == '\n'
            || ((c == '|' || (c == '&' && input.is(index + 1, '&'))) && !quoted)
        {
            return index;
        }
    }
    input.len()
}

pub(super) fn powershell_here_string(
    input: &Input,
    start: usize,
    depth: usize,
    budget: &mut Budget,
    skipped: Option<&Skipped>,
) -> R<(Vec<Command>, String, usize)> {
    let Some(header) = input.sticky(&POWERSHELL_HERE_HEADER_RE, start) else {
        return Err(O::UnterminatedQuote);
    };
    let quote = input.chars[start + 1];
    let body = start + header;
    let mut commands: Vec<Command> = vec![];
    let mut line_start = true;
    let mut index = body;
    while index < input.len() {
        budget.remaining -= 1;
        if budget.remaining < 0 {
            return Err(O::InvalidStructure);
        }
        if skip(skipped, index) {
            index += 1;
            continue;
        }
        let c = input.chars[index];
        if line_start && c == quote && input.is(index + 1, '@') {
            let end = if index > body
                && input.is(index - 1, '\n')
                && input.ati(index as isize - 2) == Some('\r')
            {
                index - 2
            } else if index > body {
                index - 1
            } else {
                index
            };
            return Ok((commands, input.slice(body, end).to_string(), index + 1));
        }
        if quote == '"' {
            if c == '`' {
                let Some((_, end)) = powershell_escape(input, index, false, skipped) else {
                    return Err(O::UnterminatedEscape);
                };
                index = end + 1;
                line_start = false;
                continue;
            }
            if c == '$' && input.is(index + 1, '{') {
                let Some(end) = powershell_braced_variable(input, index, skipped) else {
                    return Err(O::InvalidStructure);
                };
                index = end + 1;
                line_start = false;
                continue;
            }
            if c == '$' && input.is(index + 1, '(') {
                let Some((sub_skipped, raw_end)) =
                    powershell_sub_expression(input, index + 2, true, budget, skipped)
                else {
                    return Err(O::InvalidStructure);
                };
                let (nested, result_end) = scan_powershell_list(
                    input,
                    index + 2,
                    depth + 1,
                    budget,
                    Some(')'),
                    Hash::False,
                    Some(&sub_skipped),
                )?;
                commands.extend(nested);
                index = match raw_end {
                    Some(raw) if raw > result_end => raw,
                    _ => result_end,
                } + 1;
                line_start = false;
                continue;
            }
        }
        line_start = c == '\r' || c == '\n';
        index += 1;
    }
    Err(O::UnterminatedQuote)
}

pub(super) enum PsRedirect {
    None,
    Invalid,
    Op(String),
}

pub(super) fn powershell_redirect(input: &Input, index: usize) -> PsRedirect {
    let mut cursor = index;
    if input.is(cursor, '*') {
        cursor += 1;
    } else {
        while input.at(cursor).is_some_and(|c| c.is_ascii_digit()) {
            cursor += 1;
        }
    }
    if !input.is(cursor, '>') {
        return PsRedirect::None;
    }
    cursor += 1;
    if input.is(cursor, '>') {
        cursor += 1;
    }
    if input.is(cursor, '&') {
        cursor += 1;
        while input.at(cursor).is_some_and(|c| c.is_ascii_digit()) {
            cursor += 1;
        }
    }
    let redirect = input.slice(index, cursor);
    if test(&RE_PS_REDIRECT, redirect) {
        PsRedirect::Op(redirect.to_string())
    } else {
        PsRedirect::Invalid
    }
}
