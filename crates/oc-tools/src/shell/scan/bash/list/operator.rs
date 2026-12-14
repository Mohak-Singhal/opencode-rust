//! Operators and separators in the bash list scanner.

use super::super::command::{finish_bash_command, finish_bash_word};
use super::super::heredoc::{bash_heredoc_delimiter, read_bash_heredocs};
use super::super::unit::bash_operator;
use super::super::{
    BASH_CASE_OPERATORS, BASH_LIST_OPERATORS, BASH_REDIRECTS, BashContext, BashState, Kind, Phase,
    RE_FD_PREFIX, ZSH_CASE_OPERATORS, ZSH_LIST_OPERATORS, end_bash_list, pending,
};
use crate::shell::scan::{CmdRef, Dialect, Input, O, R, test};

// Steps return the last consumed index.
pub(super) fn scan_bash_operator_or_separator(
    input: &Input,
    state: &mut BashState,
    index: usize,
    depth: usize,
    ctx: &mut BashContext,
) -> R<isize> {
    let c = input.chars[index];
    let redirect = if "<>&".contains(c) {
        bash_operator(input, index, BASH_REDIRECTS)?
    } else {
        None
    };
    let case_head = state.structure_ref().map(|s| (s.kind, s.phase));
    if redirect.is_some() && matches!(case_head, Some((Kind::Case, phase)) if phase != Phase::Body)
    {
        return Err(O::InvalidRedirect);
    }
    if let Some(redirect) = redirect {
        state.has_redirect = true;
        if state.command_start.is_none() {
            state.command_start = Some(state.word_start);
        }
        if state.redirect_target {
            state.set_invalid(O::InvalidRedirect);
        }
        let fd_prefix = state.word_started
            && !state.assignment_head_unsafe
            && test(&RE_FD_PREFIX, &state.text.word);
        if fd_prefix {
            state.text.word.clear();
            state.text.literal.clear();
            state.text.output.clear();
            state.word_started = false;
        }
        if !fd_prefix {
            finish_bash_word(input, state, ctx);
        }
        if redirect.starts_with('&')
            && ctx.dialect == Dialect::Posix
            && state.ampersand_redirect_words.is_none()
        {
            state.ampersand_redirect_words = Some(state.words.len());
        }
        if state.redirect_word_count.is_none() && state.command_word_index >= 0 {
            state.redirect_word_count = Some(state.words.len());
        }
        // `" \t\n".includes(input[i] ?? "")`: the end of the input counts too.
        let after = input.at(index + redirect.len());
        if redirect == "<<" || redirect == "<<-" {
            let Some(delimiter) = bash_heredoc_delimiter(
                input,
                index + redirect.len(),
                redirect == "<<-",
                ctx.dialect,
            ) else {
                return Err(O::InvalidRedirect);
            };
            let end = delimiter.end;
            state.has_file_redirect = true;
            if state.redirect_prefix_end.is_none() {
                state.redirect_prefix_end = Some(if after.is_none_or(|c| c == ' ' || c == '\t') {
                    index + redirect.len()
                } else {
                    end + 1
                });
            }
            state.heredocs.borrow_mut().push(delimiter);
            state.word_end = end + 1;
            state.redirect_target = false;
            state.dup_redirect = false;
            return Ok(end as isize);
        }
        if after.is_none_or(|c| " \t\n".contains(c)) && state.redirect_prefix_end.is_none() {
            state.redirect_prefix_end = Some(index + redirect.len());
        }
        state.redirect_target = true;
        state.dup_redirect = redirect == "<&" || redirect == ">&";
        state.here_string = redirect == "<<<";
        return Ok((index + redirect.len()) as isize - 1);
    }
    if state.structure_ref().map(|s| s.phase) == Some(Phase::Pattern) && c == '|' {
        finish_bash_word(input, state, ctx);
        return Ok(index as isize - 1);
    }
    let structure = state.structure_ref().map(|s| (s.kind, s.phase, s.saw_in));
    let case_body = matches!(structure, Some((Kind::Case, Phase::Body, _)));
    let operators = match (ctx.dialect == Dialect::Zsh, case_body) {
        (true, true) => ZSH_CASE_OPERATORS,
        (true, false) => ZSH_LIST_OPERATORS,
        (false, true) => BASH_CASE_OPERATORS,
        (false, false) => BASH_LIST_OPERATORS,
    };
    let operator = bash_operator(input, index, operators)?;
    let separator: String = operator
        .map(str::to_string)
        .unwrap_or_else(|| c.to_string());
    if case_body && separator.starts_with(';') && separator.len() > 1 {
        if !end_bash_list(input, state, ctx) {
            return Err(O::InvalidStructure);
        }
        let s = state.structure().ok_or(O::InvalidStructure)?;
        s.phase = Phase::Pattern;
        s.pattern_started = false;
        return Ok((index + separator.len()) as isize - 1);
    }
    if let Some((Kind::Case, Phase::Header | Phase::Pattern, _)) = structure {
        if separator != "\n" {
            return Err(O::CompoundCommand);
        }
        if structure.expect("matched Some in the enclosing if-let").1 == Phase::Pattern
            && (state.word_started || !state.words.is_empty())
        {
            return Err(O::CompoundCommand);
        }
        finish_bash_word(input, state, ctx);
        return read_bash_heredocs(input, state, index, depth, ctx);
    }
    if let Some((Kind::For | Kind::Repeat, phase @ (Phase::Header | Phase::Do), saw_in)) = structure
    {
        if separator != ";" && separator != "\n" {
            return Err(O::CompoundCommand);
        }
        if phase == Phase::Header && !saw_in && !state.word_started && state.words.is_empty() {
            return Err(O::CompoundCommand);
        }
    }
    if separator == "\n" && !pending(state) {
        return read_bash_heredocs(input, state, index, depth, ctx);
    }
    if separator == ";" && ctx.dialect == Dialect::Zsh && !pending(state) && !state.dangling {
        return Ok(index as isize);
    }
    finish_bash_command(input, state, ctx, true, separator == "\n");
    if let Some((Kind::For, Phase::Header, _)) = structure {
        state.structure().ok_or(O::InvalidStructure)?.phase = Phase::Do;
    }
    state.dangling = !(separator == ";"
        || separator == "\n"
        || (separator.starts_with('&') && separator != "&&"));
    // Reprocess the newline to read pending heredoc bodies.
    if separator == "\n" && !state.heredocs.borrow().is_empty() {
        return Ok(index as isize - 1);
    }
    Ok((index + separator.len()) as isize - 1)
}

pub(super) fn bash_command_key(command: &CmdRef) -> (String, Vec<String>) {
    let command = command.borrow();
    (command.resource.clone(), command.words.clone())
}
