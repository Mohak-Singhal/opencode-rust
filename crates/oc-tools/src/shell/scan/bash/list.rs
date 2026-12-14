//! The list-level scanner loop: operators, separators, command starts, reserved words and function
//! heads.

use super::command::finish_bash_word;
use super::expansion::scan_bash_array_or_pattern;
use super::heredoc::bash_crosses_heredoc;
use super::unit::{
    ListMode, Mode, SPAN_ASSIGNMENT_SUBSCRIPT, bash_append, bash_append_char, bash_operator,
    scan_bash_nested, scan_bash_subscript, scan_bash_unit,
};
use super::{
    BASH_ASSIGNMENT_DECLARATIONS, BASH_DECLARATIONS, BASH_UNIT_STARTS, BRACE_CLOSE_AHEAD_RE,
    BashContext, BashState, BashText, Close, Heredocs, Phase, RE_DOLLAR_BACKTICK, RE_NAME,
    RE_NAME_PLUS, RE_PATTERN_TAIL, ZSH_GLOB_QUALIFIER_RE, close_bash_list, has, new_state,
};
use crate::shell::scan::{CmdRef, Dialect, Input, MAX_SUBSTITUTION_DEPTH, O, R, js_space, test};

mod command_start;
mod keyword;
mod operator;

use self::command_start::{scan_bash_command_start, token_at};
use self::keyword::{bash_function_head_length, scan_bash_keyword};
use self::operator::{bash_command_key, scan_bash_operator_or_separator};

pub(super) fn scan_bash(
    input: &Input,
    start: usize,
    depth: usize,
    ctx: &mut BashContext,
    close: Option<Close>,
    // A group shares its parent's heredocs; a substitution starts its own.
    heredocs: Option<Heredocs>,
    outer: Option<&mut BashText>,
) -> R<(Vec<CmdRef>, usize)> {
    if depth > MAX_SUBSTITUTION_DEPTH || ctx.remaining < 0 {
        return Err(O::InvalidStructure);
    }
    let scope = ListScope {
        depth,
        close,
        shared: heredocs.is_some(),
    };
    let mut state = new_state(start, heredocs, outer);
    let len = input.len();
    let mut index = start as isize - 1;
    loop {
        index += 1;
        if index as usize >= len {
            break;
        }
        ctx.remaining -= 1;
        if ctx.remaining < 0 {
            return Err(O::InvalidStructure);
        }
        match scan_bash_char(input, &mut state, ctx, &scope, index)? {
            Step::Next(next) => index = next,
            Step::Stop => break,
            Step::CloseAt(at) => return close_bash_list(input, state, ctx, at),
        }
    }

    if let Some(close) = close {
        return Err(if close == Close::Paren {
            O::CommandSubstitution
        } else {
            O::InvalidStructure
        });
    }
    if !state.heredocs.borrow().is_empty() {
        return Err(O::Heredoc);
    }
    close_bash_list(input, state, ctx, len)
}

/// The parts of a `scan_bash` call that stay fixed while its loop runs.
struct ListScope {
    depth: usize,
    close: Option<Close>,
    shared: bool,
}

/// What the `scan_bash` loop does after one character.
enum Step {
    /// Continue after setting the index to the last consumed one.
    Next(isize),
    /// Leave the loop (a comment ran to the end of input).
    Stop,
    /// Close the list at this index.
    CloseAt(usize),
}

fn scan_bash_char(
    input: &Input,
    state: &mut BashState,
    ctx: &mut BashContext,
    scope: &ListScope,
    index: isize,
) -> R<Step> {
    let i = index as usize;
    let len = input.len();
    let c = input.chars[i];
    // Line continuations are removed before tokens are read.
    if c == '\\' && input.is(i + 1, '\n') {
        return Ok(Step::Next(index + 1));
    }
    if !state.word_started
        && let Some(step) = scan_bash_word_start(input, state, ctx, scope, index)?
    {
        return Ok(step);
    }
    if c == '\\' && i + 1 >= len {
        return Err(O::UnterminatedEscape);
    }
    if !state.assignment_word
        && ("'\"\\".contains(c) || (c == '$' && (input.is(i + 1, '\'') || input.is(i + 1, '"'))))
    {
        state.assignment_head_unsafe = true;
    }
    let in_case_pattern = state.structure_ref().map(|s| s.phase) == Some(Phase::Pattern);
    // Elsewhere a parenthesized group inside a word is a Zsh glob qualifier, which can run code.
    let array = (c == '=' || c == '(')
        && state.assignment_word
        && state.text.word.len() > 1
        && state.text.word.ends_with('=')
        && !state.text.word.ends_with("==")
        && (state.command_word_index < 0
            || state
                .raw_words
                .get(state.command_word_index as usize)
                .is_some_and(|w| has(BASH_ASSIGNMENT_DECLARATIONS, w)));
    if let Some(step) = scan_bash_word_part(input, state, ctx, scope, i, in_case_pattern, array)? {
        return Ok(step);
    }
    scan_bash_punctuation(input, state, ctx, scope, index, in_case_pattern)
}

/// The start of a word: skips blanks, closes a `}` list, or reads a command start.
fn scan_bash_word_start(
    input: &Input,
    state: &mut BashState,
    ctx: &mut BashContext,
    scope: &ListScope,
    index: isize,
) -> R<Option<Step>> {
    let i = index as usize;
    let c = input.chars[i];
    state.word_start = i;
    if c == ' ' || c == '\t' {
        return Ok(Some(Step::Next(index)));
    }
    if c == '}'
        && state.words.is_empty()
        && !state.redirect_target
        && matches!(scope.close, Some(Close::Brace | Close::Nofork))
        && state.structures.is_empty()
        && (scope.shared || state.heredocs.borrow().is_empty())
        && (scope.close == Some(Close::Nofork)
            || input.sticky(&BRACE_CLOSE_AHEAD_RE, i + 1).is_some())
    {
        return Ok(Some(Step::CloseAt(i)));
    }
    if c == '}' {
        return Err(if state.structures.is_empty() {
            O::InvalidStructure
        } else {
            O::CompoundCommand
        });
    }
    if let Some(step) = scan_bash_command_start(input, state, i, scope.depth, ctx)? {
        return Ok(Some(Step::Next(step)));
    }
    Ok(None)
}

/// Nested constructs inside a word: `=(...)`, expansions, `name[subscript]=` and array or pattern groups.
fn scan_bash_word_part(
    input: &Input,
    state: &mut BashState,
    ctx: &mut BashContext,
    scope: &ListScope,
    i: usize,
    in_case_pattern: bool,
    array: bool,
) -> R<Option<Step>> {
    let depth = scope.depth;
    let len = input.len();
    let c = input.chars[i];
    if c == '=' && (!state.word_started || array) && input.is(i + 1, '(') {
        let end = scan_bash_nested(
            input,
            i + 2,
            depth,
            ctx,
            &mut state.nested_commands,
            Close::Paren,
            None,
        )?;
        state.word_started = true;
        state.text.word.push_str(input.slice(i, end + 1));
        state.word_end = end + 1;
        return Ok(Some(Step::Next(end as isize)));
    }
    let unit = if BASH_UNIT_STARTS.contains(c) {
        let allow = !state.assignment_word
            && state.command_word_index >= 0
            && !state
                .raw_words
                .first()
                .is_some_and(|w| has(BASH_DECLARATIONS, w));
        scan_bash_unit(
            input,
            i,
            depth,
            ctx,
            &mut state.nested_commands,
            Mode::Word,
            allow,
            Some(&mut state.text),
        )?
    } else {
        None
    };
    if let Some(unit) = unit {
        state.word_started = true;
        state.word_end = unit + 1;
        return Ok(Some(Step::Next(unit as isize)));
    }
    if c == '['
        && !in_case_pattern
        && !state.assignment_word
        && !state.assignment_head_unsafe
        && state.command_word_index < 0
        && test(&RE_NAME, &state.text.word)
    {
        let mut subscript: Vec<CmdRef> = vec![];
        let end = scan_bash_subscript(
            input,
            i + 1,
            depth,
            ctx,
            &mut subscript,
            &SPAN_ASSIGNMENT_SUBSCRIPT,
        )?;
        let assign = bash_operator(input, end + 1, &["+=", "="])?;
        if assign.is_some() {
            // Dash has no arrays and word-splits unquoted expansions inside `name[subscript]=value`.
            if ctx.dialect == Dialect::Posix && test(&RE_DOLLAR_BACKTICK, input.slice(i + 1, end)) {
                return Err(O::InvalidStructure);
            }
            state.nested_commands.extend(subscript);
            state.assignment_word = true;
            state.text.word.push_str(input.slice(i, end + 1));
            state.word_end = end + 1;
            return Ok(Some(Step::Next(end as isize)));
        }
    }
    if c == '('
        && (array
            || ((in_case_pattern || ctx.dialect == Dialect::Bash)
                && test(&RE_PATTERN_TAIL, &state.text.word)))
    {
        let mode = if array {
            ListMode::Array
        } else {
            ListMode::Pattern
        };
        let end =
            scan_bash_array_or_pattern(input, i, depth + 1, ctx, &mut state.nested_commands, mode)?;
        if bash_crosses_heredoc(state, input, i, end) {
            return Err(O::Heredoc);
        }
        // Zsh ends an array assignment at its closing parenthesis, so text right after it starts a command.
        if array && end + 1 < len && !" \t\n;&|<>)".contains(input.chars[end + 1]) {
            return Err(O::InvalidStructure);
        }
        state.word_started = true;
        state.text.word.push_str(input.slice(i, end + 1));
        state.word_end = end + 1;
        return Ok(Some(Step::Next(end as isize)));
    }
    Ok(None)
}

/// Comments, operators, parentheses, blanks and ordinary word characters.
fn scan_bash_punctuation(
    input: &Input,
    state: &mut BashState,
    ctx: &mut BashContext,
    scope: &ListScope,
    index: isize,
    in_case_pattern: bool,
) -> R<Step> {
    let i = index as usize;
    let c = input.chars[i];
    if c == '#' && !state.word_started {
        return Ok(match input.index_of_char('\n', i) {
            None => Step::Stop,
            Some(newline) => Step::Next(newline as isize - 1),
        });
    }
    if "<>&|;\n".contains(c) {
        let last = scan_bash_operator_or_separator(input, state, i, scope.depth, ctx)?;
        return Ok(Step::Next(last));
    }
    if in_case_pattern && c == ')' {
        finish_bash_word(input, state, ctx);
        return Ok(Step::Next(index - 1));
    }
    if c == ')' {
        if scope.close != Some(Close::Paren)
            || !state.structures.is_empty()
            || (!scope.shared && !state.heredocs.borrow().is_empty())
        {
            return Err(O::CompoundCommand);
        }
        return Ok(Step::CloseAt(i));
    }
    if c == '(' && ctx.dialect == Dialect::Zsh && state.word_started && !in_case_pattern {
        if let Some(length) = input.sticky(&ZSH_GLOB_QUALIFIER_RE, i) {
            let end = i + length - 1;
            bash_append(&mut state.text, input.slice(i, end + 1));
            state.word_end = end + 1;
            return Ok(Step::Next(end as isize));
        }
    }
    if c == '(' {
        return Err(if state.word_started {
            O::DynamicExecution
        } else {
            O::CompoundCommand
        });
    }
    if js_space(c) && !" \t\n".contains(c) {
        return Err(O::InvalidStructure);
    }
    if c == ' ' || c == '\t' {
        finish_bash_word(input, state, ctx);
        return Ok(Step::Next(index));
    }
    state.word_started = true;
    if c == '='
        && !state.assignment_word
        && !state.assignment_head_unsafe
        && test(&RE_NAME_PLUS, &state.text.word)
    {
        state.assignment_word = true;
    }
    bash_append_char(&mut state.text, c);
    state.word_end = i + 1;
    Ok(Step::Next(index))
}
