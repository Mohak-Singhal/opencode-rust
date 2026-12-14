//! The list-level scanner loop: operators, separators, command starts, reserved words and function
//! heads.

use std::collections::HashSet;

use super::command::{finish_bash_command, finish_bash_word};
use super::expansion::{scan_bash_array_or_pattern, scan_bash_conditional};
use super::heredoc::{bash_crosses_heredoc, bash_heredoc_delimiter, read_bash_heredocs};
use super::unit::{
    ListMode, Mode, SPAN_ARITHMETIC, SPAN_ASSIGNMENT_SUBSCRIPT, SPAN_FOR_ARITHMETIC, bash_append,
    bash_append_char, bash_operator, scan_bash_arithmetic, scan_bash_nested, scan_bash_subscript,
    scan_bash_unit,
};
use super::{
    BASH_ASSIGNMENT_DECLARATIONS, BASH_CASE_OPERATORS, BASH_DECLARATIONS, BASH_LIST_OPERATORS,
    BASH_NON_FUNCTION_KEYWORDS, BASH_REDIRECTS, BASH_UNIT_STARTS, BRACE_CLOSE_AHEAD_RE,
    BashContext, BashState, BashText, COPROC_AHEAD_RE, Close, DO_AHEAD_RE, FUNCTION_BODY_RE,
    FUNCTION_HEAD_RE, Heredocs, Kind, NEGATION_AHEAD_RE, Phase, RE_DOLLAR_BACKTICK, RE_FD_PREFIX,
    RE_NAME, RE_NAME_PLUS, RE_PATTERN_TAIL, SPACE_CONTINUATION_AHEAD_RE, Structure, TIME_AHEAD_RE,
    TOKEN_RE, ZSH_CASE_OPERATORS, ZSH_GLOB_QUALIFIER_RE, ZSH_LIST_OPERATORS, at_command_start,
    bash_in_header, bash_statement, close_bash_list, end_bash_list, has, new_state, pending,
};
use crate::shell::scan::{
    CmdRef, Dialect, Input, MAX_SUBSTITUTION_DEPTH, O, R, js_space, js_trim, test,
};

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
    let shared = heredocs.is_some();
    let mut state = new_state(start, heredocs, outer);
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
        // Line continuations are removed before tokens are read.
        if c == '\\' && input.is(i + 1, '\n') {
            index += 1;
            continue;
        }
        if !state.word_started {
            state.word_start = i;
            if c == ' ' || c == '\t' {
                continue;
            }
            if c == '}'
                && state.words.is_empty()
                && !state.redirect_target
                && matches!(close, Some(Close::Brace | Close::Nofork))
                && state.structures.is_empty()
                && (shared || state.heredocs.borrow().is_empty())
                && (close == Some(Close::Nofork)
                    || input.sticky(&BRACE_CLOSE_AHEAD_RE, i + 1).is_some())
            {
                return close_bash_list(input, state, ctx, i);
            }
            if c == '}' {
                return Err(if state.structures.is_empty() {
                    O::InvalidStructure
                } else {
                    O::CompoundCommand
                });
            }
            if let Some(step) = scan_bash_command_start(input, &mut state, i, depth, ctx)? {
                index = step;
                continue;
            }
        }
        if c == '\\' && i + 1 >= len {
            return Err(O::UnterminatedEscape);
        }
        if !state.assignment_word
            && ("'\"\\".contains(c)
                || (c == '$' && (input.is(i + 1, '\'') || input.is(i + 1, '"'))))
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
            index = end as isize;
            state.word_end = end + 1;
            continue;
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
            index = unit as isize;
            state.word_end = unit + 1;
            continue;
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
                if ctx.dialect == Dialect::Posix
                    && test(&RE_DOLLAR_BACKTICK, input.slice(i + 1, end))
                {
                    return Err(O::InvalidStructure);
                }
                state.nested_commands.extend(subscript);
                state.assignment_word = true;
                state.text.word.push_str(input.slice(i, end + 1));
                index = end as isize;
                state.word_end = end + 1;
                continue;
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
            let end = scan_bash_array_or_pattern(
                input,
                i,
                depth + 1,
                ctx,
                &mut state.nested_commands,
                mode,
            )?;
            if bash_crosses_heredoc(&state, input, i, end) {
                return Err(O::Heredoc);
            }
            // Zsh ends an array assignment at its closing parenthesis, so text right after it starts a command.
            if array && end + 1 < len && !" \t\n;&|<>)".contains(input.chars[end + 1]) {
                return Err(O::InvalidStructure);
            }
            state.word_started = true;
            state.text.word.push_str(input.slice(i, end + 1));
            index = end as isize;
            state.word_end = end + 1;
            continue;
        }
        if c == '#' && !state.word_started {
            match input.index_of_char('\n', i) {
                None => break,
                Some(newline) => {
                    index = newline as isize - 1;
                    continue;
                }
            }
        }
        if "<>&|;\n".contains(c) {
            index = scan_bash_operator_or_separator(input, &mut state, i, depth, ctx)?;
            continue;
        }
        if in_case_pattern && c == ')' {
            finish_bash_word(input, &mut state, ctx);
            index -= 1;
            continue;
        }
        if c == ')' {
            if close != Some(Close::Paren)
                || !state.structures.is_empty()
                || (!shared && !state.heredocs.borrow().is_empty())
            {
                return Err(O::CompoundCommand);
            }
            return close_bash_list(input, state, ctx, i);
        }
        if c == '(' && ctx.dialect == Dialect::Zsh && state.word_started && !in_case_pattern {
            if let Some(length) = input.sticky(&ZSH_GLOB_QUALIFIER_RE, i) {
                let end = i + length - 1;
                bash_append(&mut state.text, input.slice(i, end + 1));
                index = end as isize;
                state.word_end = end + 1;
                continue;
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
            finish_bash_word(input, &mut state, ctx);
            continue;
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

// Steps return the last consumed index.
fn scan_bash_operator_or_separator(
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
        let s = state.structure().unwrap();
        s.phase = Phase::Pattern;
        s.pattern_started = false;
        return Ok((index + separator.len()) as isize - 1);
    }
    if let Some((Kind::Case, Phase::Header | Phase::Pattern, _)) = structure {
        if separator != "\n" {
            return Err(O::CompoundCommand);
        }
        if structure.unwrap().1 == Phase::Pattern && (state.word_started || !state.words.is_empty())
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
        state.structure().unwrap().phase = Phase::Do;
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

fn bash_command_key(command: &CmdRef) -> (String, Vec<String>) {
    let command = command.borrow();
    (command.resource.clone(), command.words.clone())
}

fn token_at(input: &Input, index: usize) -> Option<&str> {
    input
        .sticky(&TOKEN_RE, index)
        .map(|n| input.slice(index, index + n))
}

fn scan_bash_command_start(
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
    if let Some((_, Phase::Pattern, pattern_started)) = snapshot {
        if !pattern_started && state.words.is_empty() && c == '(' {
            state.structure().unwrap().pattern_started = true;
            return Ok(Some(index as isize));
        }
        if c == '|' {
            if state.words.is_empty() {
                return Err(O::CompoundCommand);
            }
            finish_bash_word(input, state, ctx);
            state.structure().unwrap().pattern_started = true;
            return Ok(Some(index as isize));
        }
        if c == ')' {
            if state.words.is_empty() {
                return Err(O::CompoundCommand);
            }
            finish_bash_command(input, state, ctx, false, false);
            let s = state.structure().unwrap();
            s.phase = Phase::Body;
            s.count = 0;
            return Ok(Some(index as isize));
        }
    }
    if let Some((Kind::For, Phase::Header, _)) = snapshot {
        if c == '(' && !input.is(index + 1, '(') {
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
            let s = state.structure().unwrap();
            s.phase = Phase::Do;
            s.parenthesized = true;
            if input.sticky(&DO_AHEAD_RE, end + 1).is_none() {
                state.structures.pop();
            }
            return Ok(Some(end as isize));
        }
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
    if compound_open == Some("((") {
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
                    let s = state.structure().unwrap();
                    s.phase = Phase::Do;
                    s.saw_in = true;
                } else {
                    bash_statement(state);
                    state.compound_end = true;
                }
                return Ok(Some(end as isize));
            }
            None => {
                if for_header {
                    return Err(O::InvalidStructure);
                }
            }
        }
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

fn scan_bash_keyword(
    input: &Input,
    state: &mut BashState,
    index: usize,
    depth: usize,
    ctx: &mut BashContext,
) -> R<Option<isize>> {
    let c = input.chars[index];
    if !(c.is_ascii_alphabetic() || c == '_') {
        return Ok(None);
    }
    let token: Option<String> = token_at(input, index).map(str::to_string);
    let token = token.as_deref();
    let end = (index + token.map_or(0, |t| t.chars().count())) as isize - 1;
    let snap = state.structure_ref().map(|s| {
        (
            s.kind,
            s.phase,
            s.saw_in,
            s.parenthesized,
            s.pattern_started,
        )
    });
    if let Some((Kind::Case, Phase::Header, ..)) = snap {
        if token == Some("in") {
            if state.words.len() != 1 || state.has_redirect {
                return Err(O::CompoundCommand);
            }
            finish_bash_command(input, state, ctx, false, false);
            let s = state.structure().unwrap();
            s.phase = Phase::Pattern;
            s.pattern_started = false;
            return Ok(Some(end));
        }
    }
    if let Some((Kind::For, phase @ (Phase::Header | Phase::Do), false, false, _)) = snap {
        if token == Some("in") && (phase == Phase::Do || !state.words.is_empty()) {
            let s = state.structure().unwrap();
            s.saw_in = true;
            s.phase = Phase::Header;
            return Ok(Some(end));
        }
    }
    if let Some((_, Phase::Pattern, _, _, false)) = snap {
        if state.words.is_empty() && token == Some("esac") {
            state.structures.pop();
            bash_statement(state);
            state.compound_end = true;
            return Ok(Some(end));
        }
    }
    // POSIX `for name do` omits the in list.
    if let Some((Kind::For, Phase::Header, false, ..)) = snap {
        if state.words.len() == 1 && !state.has_redirect && token == Some("do") {
            finish_bash_command(input, state, ctx, false, false);
            state.structure().unwrap().phase = Phase::Do;
        }
    }
    let in_header = bash_in_header(state);
    if let Some(tok) = token {
        let phase_now = state.structure_ref().map(|s| s.phase);
        if ["then", "elif", "else", "fi", "do", "done", "esac"].contains(&tok)
            && state.words.is_empty()
            && !state.redirect_target
            && (!in_header || (tok == "do" && phase_now == Some(Phase::Do)))
        {
            // Bash and Dash read a reserved word after a redirect as a command word, while Zsh reads a keyword.
            if (state.has_redirect && ctx.dialect != Dialect::Zsh)
                || !end_bash_list(input, state, ctx)
                || state.structures.is_empty()
            {
                return Err(O::CompoundCommand);
            }
            let s = state.structure().unwrap();
            if tok == "then" {
                if s.kind != Kind::If || s.phase != Phase::Condition || s.count == 0 {
                    return Err(O::CompoundCommand);
                }
                s.phase = Phase::Body;
                s.count = 0;
                return Ok(Some(end));
            }
            if tok == "elif" || tok == "else" {
                if s.kind != Kind::If || s.phase != Phase::Body || s.count == 0 || s.saw_else {
                    return Err(O::CompoundCommand);
                }
                s.phase = if tok == "elif" {
                    Phase::Condition
                } else {
                    Phase::Body
                };
                s.saw_else = tok == "else";
                s.count = 0;
                return Ok(Some(end));
            }
            let looping = matches!(s.kind, Kind::For | Kind::While | Kind::Until | Kind::Repeat);
            if tok == "do" {
                if !looping
                    || !matches!(s.phase, Phase::Condition | Phase::Do)
                    || (s.kind != Kind::For && s.kind != Kind::Repeat && s.count == 0)
                {
                    return Err(O::CompoundCommand);
                }
                s.phase = Phase::Body;
                s.count = 0;
                return Ok(Some(end));
            }
            if (tok == "fi" && (s.kind != Kind::If || s.phase != Phase::Body || s.count == 0))
                || (tok == "done" && (!looping || s.phase != Phase::Body || s.count == 0))
                || (tok == "esac" && (s.kind != Kind::Case || s.phase == Phase::Header))
            {
                return Err(O::CompoundCommand);
            }
            state.structures.pop();
            bash_statement(state);
            state.compound_end = true;
            return Ok(Some(end));
        }
    }
    if !at_command_start(state) {
        return Ok(None);
    }
    let definition_length = bash_function_head_length(input, index);
    if definition_length > 0 {
        return Ok(Some((index + definition_length) as isize - 1));
    }
    let kind = match token {
        Some("if") => Some(Kind::If),
        Some("while") => Some(Kind::While),
        Some("until") => Some(Kind::Until),
        Some("for") | Some("select") => Some(Kind::For),
        Some("case") => Some(Kind::Case),
        Some("repeat") if ctx.dialect != Dialect::Bash => Some(Kind::Repeat),
        _ => None,
    };
    if let Some(kind) = kind {
        if depth + state.structures.len() >= MAX_SUBSTITUTION_DEPTH {
            return Err(O::CompoundCommand);
        }
        let phase = if matches!(kind, Kind::For | Kind::Case | Kind::Repeat) {
            Phase::Header
        } else {
            Phase::Condition
        };
        state.structures.push(Structure {
            kind,
            phase,
            count: 0,
            saw_else: false,
            saw_in: false,
            pattern_started: false,
            parenthesized: false,
        });
        // The compound command itself satisfies a preceding list operator.
        state.dangling = false;
        return Ok(Some(end));
    }
    if token == Some("coproc") {
        if let Some(n) = input.sticky(&COPROC_AHEAD_RE, index) {
            if n > 0 {
                return Ok(Some((index + n) as isize - 1));
            }
        }
    }
    if token == Some("time") {
        if let Some(n) = input.sticky(&TIME_AHEAD_RE, index) {
            if n > 0 {
                return Ok(Some((index + n) as isize - 1));
            }
        }
    }
    Ok(None)
}

fn bash_function_head_length(input: &Input, start: usize) -> usize {
    let Some(head) = input.sticky_caps(&FUNCTION_HEAD_RE, start) else {
        return 0;
    };
    let truthy = |i: usize| {
        head.get(i)
            .and_then(|g| g.as_deref())
            .is_some_and(|g| !g.is_empty())
    };
    let group2 = head.get(2).and_then(|g| g.as_deref()).unwrap_or("");
    let reject = if truthy(1) {
        !truthy(2)
    } else {
        !truthy(3) || has(BASH_NON_FUNCTION_KEYWORDS, group2)
    };
    if reject {
        return 0;
    }
    let whole = head[0].as_deref().unwrap_or("").chars().count();
    let trailing = head
        .get(4)
        .and_then(|g| g.as_deref())
        .unwrap_or("")
        .chars()
        .count();
    // Blanks, comments, and newlines before the body stay for the caller, where newlines start heredoc bodies.
    if input.sticky(&FUNCTION_BODY_RE, start + whole).is_some() {
        whole - trailing
    } else {
        0
    }
}
