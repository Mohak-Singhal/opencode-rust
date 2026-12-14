//! Word and command completion: cooking finished words, deciding how builtins evaluate their
//! arguments, and recording finished commands with their heredocs.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::LazyLock;

use fancy_regex::Regex;

use super::unit::bash_evaluates_expansion;
use super::{
    BASH_ASSIGNMENT_DECLARATIONS, BASH_BINDING_BUILTINS, BASH_DECLARATIONS, BASH_PRECOMMANDS,
    BashContext, BashState, Evaluation, Kind, Phase, RE_CF, RE_DECL_ARRAY_VALUE, RE_EFIN,
    RE_EXEC_A, RE_PRINT_V, RE_PRINTF_V, RE_SET_A, RE_SET_K, RE_SET_O, RE_SETOPT_M, RE_SETOPT_NAMES,
    RE_SETOPT_STRIP, RE_WAIT_P, RE_WAIT_P_END, RE_ZSH_SINK_WORD, ZSH_ARITHMETIC_BUILTINS,
    ZSH_PRECOMMANDS, bash_in_header, bash_statement, has,
};
use crate::shell::scan::{CmdRef, Command, Dialect, Input, O, re, test};

pub(super) fn finish_bash_word(input: &Input, state: &mut BashState, ctx: &mut BashContext) {
    if !state.word_started {
        return;
    }
    if state.text.word.contains("PS4") {
        ctx.eval_sink = true;
    }
    let evaluation = bash_word_evaluation(state, ctx);
    if ctx.dialect != Dialect::Bash
        && (state.text.word.contains("NULLCMD")
            || ((state.assignment_word || evaluation == Some(Evaluation::Binding))
                && test(&RE_ZSH_SINK_WORD, &state.text.word)))
    {
        state.set_invalid(O::DynamicExecution);
    }
    if let Some(evaluation) = evaluation {
        if bash_evaluates_expansion(&state.text, evaluation, ctx) {
            state.set_invalid(O::DynamicExecution);
        }
    }
    if state.text.word != state.text.literal && state.command_word_index >= 0 {
        let builtin = state.word_at(bash_builtin_index(state, ctx));
        if matches!(builtin, Some("declare" | "typeset" | "local")) {
            ctx.eval_sink = true;
        }
    }
    if let Some(outer) = state.outer.as_deref_mut() {
        outer
            .output
            .push_str(&format!(" {} {}", state.text.literal, state.text.output));
    }
    let redirect_target = state.redirect_target;
    let repeat_header = matches!(state.structure_ref(), Some(s) if s.kind == Kind::Repeat && s.phase == Phase::Header);
    if !redirect_target && repeat_header {
        state
            .structure()
            .expect("repeat_header implies a structure is open")
            .phase = Phase::Do;
    }
    if !redirect_target && !repeat_header {
        if !state.assignment_word && state.command_word_index < 0 {
            state.command_word_index = state.words.len() as isize;
        }
        if state.command_start.is_none() {
            state.command_start = Some(state.word_start);
        }
        let word = std::mem::take(&mut state.text.word);
        state.words.push(word);
        // Unquoted trailing continuations are ignored syntax, not part of the raw token.
        state
            .raw_words
            .push(input.slice(state.word_start, state.word_end).to_string());
    }
    if redirect_target {
        static DUP_TARGET: LazyLock<Regex> = LazyLock::new(|| re(r"^(?:\d+-?|-)$"));
        if !state.dup_redirect || !test(&DUP_TARGET, input.slice(state.word_start, state.word_end))
        {
            state.has_file_redirect = true;
        }
        if state.redirect_prefix_end.is_none() {
            state.redirect_prefix_end = Some(state.word_end);
        }
    }
    state.redirect_target = false;
    state.dup_redirect = false;
    state.here_string = false;
    state.text.word.clear();
    state.text.literal.clear();
    state.text.output.clear();
    state.word_started = false;
    state.assignment_word = false;
    state.assignment_head_unsafe = false;
}

/// How the shell evaluates the current word's literal text.
fn bash_word_evaluation(state: &BashState, ctx: &BashContext) -> Option<Evaluation> {
    if state.redirect_target {
        return if state.here_string {
            Some(Evaluation::Deferred)
        } else {
            None
        };
    }
    if let Some(structure) = state.structure_ref() {
        if structure.kind == Kind::Repeat && structure.phase == Phase::Header {
            return Some(Evaluation::Arithmetic);
        }
        if structure.kind == Kind::For && structure.phase == Phase::Header && structure.saw_in {
            return Some(Evaluation::Deferred);
        }
    }
    if state.command_word_index < 0 {
        return if state.assignment_word {
            Some(Evaluation::Deferred)
        } else {
            None
        };
    }
    let name = bash_builtin_index(state, ctx);
    let command = state.word_at(name)?;
    let rest = |from: isize| -> &[String] {
        let from = from.max(0) as usize;
        if from >= state.words.len() {
            &[]
        } else {
            &state.words[from..]
        }
    };
    if command == "let" || (ctx.dialect != Dialect::Bash && has(ZSH_ARITHMETIC_BUILTINS, command)) {
        return Some(Evaluation::Arithmetic);
    }
    if command == "set" {
        return if rest(name + 1).iter().any(|w| test(&RE_SET_A, w)) {
            Some(Evaluation::Binding)
        } else {
            Some(Evaluation::Deferred)
        };
    }
    if has(BASH_BINDING_BUILTINS, command) {
        let options = rest(name + 1);
        if options
            .iter()
            .any(|w| w.starts_with('-') && test(&RE_EFIN, w))
        {
            return Some(Evaluation::Arithmetic);
        }
        // A plain `name=value` declaration without options binds a scalar unless Bash re-parses an existing array.
        if state.assignment_word
            && has(BASH_ASSIGNMENT_DECLARATIONS, command)
            && options.iter().all(|w| !w.starts_with('-'))
            && (command == "export"
                || command == "readonly"
                || ctx.dialect == Dialect::Zsh
                || !test(&RE_DECL_ARRAY_VALUE, &state.text.word))
        {
            return Some(Evaluation::Deferred);
        }
        return Some(Evaluation::Binding);
    }
    if command == "printf" || command == "print" {
        let flag: &Regex = if command == "print" {
            &RE_PRINT_V
        } else {
            &RE_PRINTF_V
        };
        let any = rest(name + 1).iter().any(|w| test(flag, w)) || test(flag, &state.text.word);
        return if any { Some(Evaluation::Binding) } else { None };
    }
    if command == "wait" {
        return if test(&RE_WAIT_P, &state.text.word)
            || test(
                &RE_WAIT_P_END,
                state.words.last().map(String::as_str).unwrap_or(""),
            ) {
            Some(Evaluation::Binding)
        } else {
            None
        };
    }
    if command == "test" || command == "[" {
        let last = state.words.last().map(String::as_str);
        if last == Some("-v") {
            return Some(Evaluation::Binding);
        }
        if ctx.dialect != Dialect::Bash && last == Some("-t") {
            return Some(Evaluation::Arithmetic);
        }
    }
    None
}

/// Index of the word naming the builtin that runs, skipping precommand wrappers and their options.
fn bash_builtin_index(state: &BashState, ctx: &BashContext) -> isize {
    let mut name = state.command_word_index;
    loop {
        let current = state.word_at(name).unwrap_or("");
        if !(has(BASH_PRECOMMANDS, current)
            || (ctx.dialect != Dialect::Bash && has(ZSH_PRECOMMANDS, current)))
        {
            break;
        }
        let precommand = current.to_string();
        name += 1;
        while precommand != "-" && state.word_at(name).is_some_and(|w| w.starts_with('-')) {
            if precommand == "exec"
                && test(
                    &RE_EXEC_A,
                    state
                        .word_at(name)
                        .expect("loop condition checked the word exists"),
                )
            {
                name += 1;
            }
            name += 1;
        }
    }
    name
}

pub(super) fn finish_bash_command(
    input: &Input,
    state: &mut BashState,
    ctx: &mut BashContext,
    boundary: bool,
    newline: bool,
) {
    finish_bash_word(input, state, ctx);
    if state.redirect_target {
        state.set_invalid(O::InvalidRedirect);
    }
    state.redirect_target = false;
    if state.compound_end && !state.words.is_empty() {
        state.set_invalid(O::InvalidStructure);
    }
    let name = state.command_word_index;
    let in_header = bash_in_header(state);
    if name >= 0 && state.word_at(name).is_none_or(str::is_empty) {
        state.set_invalid(O::InvalidStructure);
    }
    if name >= 0 && !in_header {
        register_named_command(input, state, ctx, name, newline);
    } else if name < 0
        && !in_header
        && state.command_start.is_some()
        && (state.has_file_redirect || (state.has_redirect && !state.compound_end))
    {
        register_redirect_only_command(input, state, newline);
    }
    for heredoc in state.heredocs.borrow_mut().iter_mut() {
        heredoc.owned = true;
    }
    if boundary
        && state.words.is_empty()
        && !state.has_redirect
        && !state.compound_end
        && !in_header
    {
        state.set_invalid(O::InvalidStructure);
    }
    if state.words.len() > state.ampersand_redirect_words.unwrap_or(usize::MAX) {
        state.set_invalid(O::InvalidRedirect);
    }
    let nested = std::mem::take(&mut state.nested_commands);
    state.commands.extend(nested);
    if !in_header && (!state.words.is_empty() || state.has_redirect) {
        bash_statement(state);
    }
    reset_command_state(state);
}

/// Records a command that has a name word, applies builtin effects, and claims heredocs.
fn register_named_command(
    input: &Input,
    state: &mut BashState,
    ctx: &mut BashContext,
    name: isize,
    newline: bool,
) {
    let n = name as usize;
    let start = state.command_start.unwrap_or(0);
    let resource = input
        .slice(start, state.word_end)
        .trim_matches([' ', '\t', '\n'])
        .to_string();
    let first_raw = state.raw_words.first().map(String::as_str).unwrap_or("");
    let declaration = n == 0
        && !state.has_redirect
        && has(BASH_DECLARATIONS, first_raw)
        && resource.starts_with(first_raw);
    let redirect_word_count = match state.redirect_word_count {
        Some(count) if count < state.words.len() => Some(count.saturating_sub(n)),
        _ => None,
    };
    let command = Rc::new(RefCell::new(Command {
        resource,
        words: state
            .words
            .get(n..)
            .map(<[String]>::to_vec)
            .unwrap_or_default(),
        raw_words: state
            .raw_words
            .get(n..)
            .map(<[String]>::to_vec)
            .unwrap_or_default(),
        word_ends: None,
        statement_head: false,
        declaration,
        redirect_word_count,
        redirect_prefix_end: None,
    }));
    state.commands.push(command.clone());
    apply_builtin_effects(state, ctx);
    own_heredocs(state, &command, newline);
}

/// Flags dynamic-execution builtins and marks heredocs bound by binding builtins.
fn apply_builtin_effects(state: &mut BashState, ctx: &mut BashContext) {
    let builtin = bash_builtin_index(state, ctx);
    let builtin_name = state.word_at(builtin).map(str::to_string);
    let builtin_args: Vec<String> = if builtin + 1 < state.words.len() as isize {
        state.words[(builtin + 1) as usize..].to_vec()
    } else {
        vec![]
    };
    let builtin_name_str = builtin_name.as_deref();
    if builtin_name_str == Some("eval") {
        ctx.eval_sink = true;
    }
    if builtin_name_str == Some("set")
        && builtin_args
            .iter()
            .any(|w| test(&RE_SET_K, w) || w == "keyword")
    {
        state.set_invalid(O::DynamicExecution);
    }
    // Dash expands an alias defined earlier in the same script, which can name any command.
    if builtin_name_str == Some("alias") && builtin_args.iter().any(|w| w.contains('=')) {
        state.set_invalid(O::DynamicExecution);
    }
    // Zsh options such as globsubst, kshglob, and promptsubst enable evaluation on expansions and print -P.
    if ctx.dialect != Dialect::Bash
        && (builtin_name_str == Some("emulate")
            || ((builtin_name_str == Some("setopt")
                || builtin_name_str == Some("unsetopt")
                || (builtin_name_str == Some("set")
                    && builtin_args.iter().any(|w| test(&RE_SET_O, w))))
                && builtin_args.iter().any(|w| {
                    if test(&RE_SETOPT_M, w) {
                        return true;
                    }
                    let stripped = RE_SETOPT_STRIP
                        .replace(w, "")
                        .to_lowercase()
                        .replace(['_', '-'], "");
                    test(&RE_SETOPT_NAMES, &stripped)
                })))
    {
        state.set_invalid(O::DynamicExecution);
    }
    // Bash compgen -C and -F execute their argument immediately to generate completions.
    if ctx.dialect != Dialect::Zsh
        && builtin_name_str == Some("compgen")
        && builtin_args
            .iter()
            .any(|w| w.starts_with('-') && test(&RE_CF, w))
    {
        state.set_invalid(O::DynamicExecution);
    }
    if has(BASH_BINDING_BUILTINS, builtin_name_str.unwrap_or("")) {
        for heredoc in state.heredocs.borrow_mut().iter_mut() {
            if heredoc.binding.is_none() {
                heredoc.binding = Some(true);
            }
        }
    }
}

/// Records a command made only of redirections (no command word).
fn register_redirect_only_command(input: &Input, state: &mut BashState, newline: bool) {
    let command_start = state.command_start.unwrap_or(0);
    let raw_span = input.slice(command_start, state.word_end);
    let leading = raw_span.len() - raw_span.trim_start_matches([' ', '\t', '\n']).len();
    let resource = raw_span[leading..]
        .trim_end_matches([' ', '\t', '\n'])
        .to_string();
    if !resource.is_empty() {
        let length = resource.chars().count();
        let prefix_end = match state.redirect_prefix_end {
            Some(end) => (end as isize - command_start as isize - leading as isize)
                .min(length as isize)
                .max(1) as usize,
            None => length,
        };
        let prefix_token: String = resource.chars().take(prefix_end).collect();
        let command = Rc::new(RefCell::new(Command {
            resource,
            words: vec![prefix_token.clone()],
            raw_words: vec![prefix_token],
            redirect_prefix_end: Some(prefix_end),
            ..Default::default()
        }));
        state.commands.push(command.clone());
        own_heredocs(state, &command, newline);
    }
}

/// Clears the per-command fields once a command is finished.
fn reset_command_state(state: &mut BashState) {
    state.words.clear();
    state.raw_words.clear();
    state.command_word_index = -1;
    state.command_start = None;
    state.dup_redirect = false;
    state.has_redirect = false;
    state.has_file_redirect = false;
    state.redirect_word_count = None;
    state.redirect_prefix_end = None;
    state.ampersand_redirect_words = None;
    state.compound_end = false;
    state.dangling = false;
}

/// Attaches the heredocs no earlier command owns to `command` when a newline ends it.
fn own_heredocs(state: &BashState, command: &CmdRef, newline: bool) {
    for heredoc in state.heredocs.borrow_mut().iter_mut() {
        if heredoc.owned {
            continue;
        }
        heredoc.owned = true;
        if newline {
            heredoc.command = Some(command.clone());
            heredoc.start = state.command_start;
        }
    }
}
