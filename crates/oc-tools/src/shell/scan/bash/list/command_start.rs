//! Command starts: first words, pattern phases, `for` value lists and arithmetic commands.

use std::collections::HashSet;

use super::super::command::{finish_bash_command, finish_bash_word};
use super::super::expansion::{scan_bash_array_or_pattern, scan_bash_conditional};
use super::super::heredoc::bash_crosses_heredoc;
use super::super::unit::{
    ListMode, SPAN_ARITHMETIC, SPAN_FOR_ARITHMETIC, bash_operator, scan_bash_arithmetic,
};
use super::super::{
    BashContext, BashState, Close, DO_AHEAD_RE, Kind, NEGATION_AHEAD_RE, Phase,
    SPACE_CONTINUATION_AHEAD_RE, TOKEN_RE, at_command_start, bash_statement,
};
use crate::shell::scan::{Dialect, Input, O, R, js_trim};

use super::{bash_command_key, bash_function_head_length, scan_bash, scan_bash_keyword};

pub(super) fn token_at(input: &Input, index: usize) -> Option<&str> {
    input
        .sticky(&TOKEN_RE, index)
        .map(|n| input.slice(index, index + n))
}

pub(super) fn scan_bash_command_start(
    input: &Input,
    state: &mut BashState,
    index: usize,
    depth: usize,
    ctx: &mut BashContext,
) -> R<Option<isize>> {
    let c = input.chars[index];
    let snapshot = state
        .structure_ref()
        .map(|s| (s.kind, s.phase, s.pattern_started));
    if let Some((_, Phase::Pattern, pattern_started)) = snapshot
        && let Some(step) = scan_pattern_phase(input, state, ctx, index, pattern_started)?
    {
        return Ok(Some(step));
    }
    if let Some((Kind::For, Phase::Header, _)) = snapshot
        && c == '('
        && !input.is(index + 1, '(')
    {
        return scan_for_value_list(input, state, ctx, index, depth).map(Some);
    }
    // `structure` in upstream is captured before this pop and stays the popped value afterwards.
    let mut stale: Option<(Kind, Phase)> = None;
    if let Some((Kind::Repeat, Phase::Do, _)) = snapshot {
        if c != '\n' && c != '#' && c != ';' && token_at(input, index) != Some("do") {
            state.structures.pop();
            stale = Some((Kind::Repeat, Phase::Do));
        }
    }
    if let Some(step) = scan_bash_keyword(input, state, index, depth, ctx)? {
        return Ok(Some(step));
    }
    let current = || -> Option<(Kind, Phase)> {
        stale.or_else(|| state.structure_ref().map(|s| (s.kind, s.phase)))
    };
    let structure = current();
    if let Some((Kind::For, Phase::Do)) = structure {
        if c != '\n' && c != '#' && c != ';' {
            if c != '{'
                || input
                    .sticky(&SPACE_CONTINUATION_AHEAD_RE, index + 1)
                    .is_none()
            {
                return Err(O::CompoundCommand);
            }
            state.structures.pop();
        }
    }
    let at_start = at_command_start(state);
    let function_head = if at_start && c == '(' {
        bash_function_head_length(input, index)
    } else {
        0
    };
    if function_head > 0 {
        return Ok(Some((index + function_head) as isize - 1));
    }
    if at_start && c == '!' && input.sticky(&NEGATION_AHEAD_RE, index + 1).is_some() {
        return Ok(Some(index as isize));
    }
    let for_header = structure == Some((Kind::For, Phase::Header));
    let compound_open = if (at_start || for_header) && (c == '(' || c == '[') {
        bash_operator(input, index, &["((", "[["])?
    } else {
        None
    };
    if compound_open == Some("((")
        && let Some(end) = scan_arithmetic_command(input, state, ctx, index, depth, for_header)?
    {
        return Ok(Some(end));
    }
    if at_start
        && (c == '('
            || (c == '{'
                && input
                    .sticky(&SPACE_CONTINUATION_AHEAD_RE, index + 1)
                    .is_some()))
    {
        let close = if c == '{' { Close::Brace } else { Close::Paren };
        let (commands, end) = scan_bash(
            input,
            index + 1,
            depth + 1,
            ctx,
            Some(close),
            Some(state.heredocs.clone()),
            None,
        )?;
        if js_trim(input.slice(index + 1, end)).is_empty() {
            return Err(O::InvalidStructure);
        }
        state.commands.extend(commands);
        bash_statement(state);
        state.compound_end = true;
        return Ok(Some(end as isize));
    }
    if at_start
        && compound_open == Some("[[")
        && input
            .sticky(&SPACE_CONTINUATION_AHEAD_RE, index + 2)
            .is_some()
    {
        let end = scan_bash_conditional(input, index + 2, depth, ctx, &mut state.commands)?;
        if bash_crosses_heredoc(state, input, index, end) {
            return Err(O::Heredoc);
        }
        bash_statement(state);
        state.compound_end = true;
        return Ok(Some(end as isize));
    }
    Ok(None)
}

/// Inside a `case` pattern list: `(`, `|` and `)` separate patterns.
fn scan_pattern_phase(
    input: &Input,
    state: &mut BashState,
    ctx: &mut BashContext,
    index: usize,
    pattern_started: bool,
) -> R<Option<isize>> {
    let c = input.chars[index];
    if !pattern_started && state.words.is_empty() && c == '(' {
        state
            .structure()
            .ok_or(O::InvalidStructure)?
            .pattern_started = true;
        return Ok(Some(index as isize));
    }
    if c == '|' {
        if state.words.is_empty() {
            return Err(O::CompoundCommand);
        }
        finish_bash_word(input, state, ctx);
        state
            .structure()
            .ok_or(O::InvalidStructure)?
            .pattern_started = true;
        return Ok(Some(index as isize));
    }
    if c == ')' {
        if state.words.is_empty() {
            return Err(O::CompoundCommand);
        }
        finish_bash_command(input, state, ctx, false, false);
        let s = state.structure().ok_or(O::InvalidStructure)?;
        s.phase = Phase::Body;
        s.count = 0;
        return Ok(Some(index as isize));
    }
    Ok(None)
}

/// The parenthesized value list of a Zsh `for (...)` header.
fn scan_for_value_list(
    input: &Input,
    state: &mut BashState,
    ctx: &mut BashContext,
    index: usize,
    depth: usize,
) -> R<isize> {
    let end = scan_bash_array_or_pattern(
        input,
        index,
        depth + 1,
        ctx,
        &mut state.nested_commands,
        ListMode::Array,
    )?;
    if bash_crosses_heredoc(state, input, index, end) {
        return Err(O::Heredoc);
    }
    finish_bash_command(input, state, ctx, false, false);
    // Zsh permits a sublist or brace group directly after the value list, without do/done.
    let s = state.structure().ok_or(O::InvalidStructure)?;
    s.phase = Phase::Do;
    s.parenthesized = true;
    if input.sticky(&DO_AHEAD_RE, end + 1).is_none() {
        state.structures.pop();
    }
    Ok(end as isize)
}

/// An `((` arithmetic command or `for ((` header. `None` when `((` does not close as arithmetic.
fn scan_arithmetic_command(
    input: &Input,
    state: &mut BashState,
    ctx: &mut BashContext,
    index: usize,
    depth: usize,
    for_header: bool,
) -> R<Option<isize>> {
    if for_header && !state.words.is_empty() {
        return Err(O::CompoundCommand);
    }
    let span = if for_header {
        &SPAN_FOR_ARITHMETIC
    } else {
        &SPAN_ARITHMETIC
    };
    match scan_bash_arithmetic(input, index + 2, depth, ctx, &mut state.commands, span)? {
        Some(end) => {
            if bash_crosses_heredoc(state, input, index, end) {
                return Err(O::Heredoc);
            }
            if !for_header && ctx.dialect == Dialect::Posix {
                // Dash reads `((` as two nested subshells, so posix reports both readings.
                let (commands, sub_end) = scan_bash(
                    input,
                    index + 1,
                    depth + 1,
                    ctx,
                    Some(Close::Paren),
                    None,
                    None,
                )?;
                if sub_end != end {
                    return Err(O::CompoundCommand);
                }
                let seen: HashSet<(String, Vec<String>)> =
                    state.commands.iter().map(bash_command_key).collect();
                state.commands.extend(
                    commands
                        .into_iter()
                        .filter(|c| !seen.contains(&bash_command_key(c))),
                );
            }
            if for_header {
                let s = state.structure().ok_or(O::InvalidStructure)?;
                s.phase = Phase::Do;
                s.saw_in = true;
            } else {
                bash_statement(state);
                state.compound_end = true;
            }
            Ok(Some(end as isize))
        }
        None => {
            if for_header {
                return Err(O::InvalidStructure);
            }
            Ok(None)
        }
    }
}
