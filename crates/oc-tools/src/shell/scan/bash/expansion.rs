//! Parameter expansions (`${...}`), `[[ ... ]]` conditionals, and array or extended-glob
//! parenthesized words.

use super::unit::{
    ListMode, Mode, SPAN_DOUBLE, SPAN_PARAMETER_QUOTE, SPAN_SUBSCRIPT, bash_ansi_quote,
    bash_append_char, bash_evaluates_expansion, bash_operator, scan_bash_nested, scan_bash_span,
    scan_bash_subscript, scan_bash_unit,
};
use super::{
    BASH_ARITHMETIC_COMPARISONS, BRACE_CLOSE_AHEAD_RE, BashContext, BashText, Close, Evaluation,
    LINE_CONTINUATION_RE, PARAMETER_NAME_RE, PARAMETER_PREFIX_RE, PARAMETER_PROMPT_RE, RE_NULLCMD,
    RE_ZSH_SINK_NAME, ZSH_GLOB_QUALIFIER_RE, has,
};
use crate::shell::scan::{CmdRef, Dialect, Input, MAX_SUBSTITUTION_DEPTH, O, R, test};

pub(super) fn scan_bash_parameter(
    input: &Input,
    start: usize,
    depth: usize,
    ctx: &mut BashContext,
    commands: &mut Vec<CmdRef>,
    quoted: bool,
    text: &mut BashText,
) -> R<usize> {
    let name_start = start + input.sticky(&PARAMETER_PREFIX_RE, start).unwrap_or(0);
    // The operands of ${name:offset:length} are arithmetic, and ${name:=word} or ${name=word} binds a variable.
    let mut colon: isize = match input.sticky(&PARAMETER_NAME_RE, name_start) {
        Some(n) => (name_start + n) as isize,
        None => -1,
    };
    let name = if colon > name_start as isize {
        input.slice(name_start, colon as usize).replace("\\\n", "")
    } else {
        String::new()
    };
    if ctx.dialect != Dialect::Bash
        && (test(&RE_NULLCMD, &name)
            || (test(&RE_ZSH_SINK_NAME, &name)
                && input.ati(colon).is_none_or(|c| "[=:".contains(c))))
    {
        return Err(O::DynamicExecution);
    }
    if name == "PS4" {
        ctx.eval_sink = true;
    }
    let mut evaluation: Option<Evaluation> = None;
    let mut word_offset = 0;
    let mut literal_offset = 0;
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
        if c == '}' {
            if let Some(evaluation) = evaluation {
                let slice = BashText {
                    word: text.word.get(word_offset..).unwrap_or("").to_string(),
                    literal: text.literal.get(literal_offset..).unwrap_or("").to_string(),
                    output: text.output.clone(),
                };
                if bash_evaluates_expansion(&slice, evaluation, ctx) {
                    return Err(O::DynamicExecution);
                }
            }
            return Ok(i);
        }
        if index == colon && evaluation.is_none() {
            if c == ':' && !input.at(i + 1).is_none_or(|n| "-=?+".contains(n)) {
                evaluation = Some(Evaluation::Arithmetic);
            }
            if c == '=' || (c == ':' && input.is(i + 1, '=')) {
                evaluation = Some(Evaluation::Deferred);
            }
            if evaluation.is_some() {
                word_offset = text.word.len();
                literal_offset = text.literal.len();
            }
        }
        // Bash ${name@P} evaluates the value as prompt text.
        if c == '@' && input.sticky(&PARAMETER_PROMPT_RE, i).is_some() {
            return Err(O::DynamicExecution);
        }
        // Zsh globs an unquoted parameter's words, where a parenthesized group can be a glob qualifier.
        if !quoted && ctx.dialect != Dialect::Bash && c == '(' && i > start {
            return Err(O::DynamicExecution);
        }
        if quoted && c == '\'' && input.ati(i as isize - 1) == Some('$') {
            let (value, _) = bash_ansi_quote(input, i, ctx.dialect, true)?;
            text.literal.push_str(&value);
        }
        let subscript = index == colon && c == '[';
        let unit = if subscript {
            Some(scan_bash_subscript(
                input,
                i + 1,
                depth,
                ctx,
                commands,
                &SPAN_SUBSCRIPT,
            )?)
        } else if quoted && c == '\'' {
            Some(scan_bash_span(
                input,
                i + 1,
                depth,
                ctx,
                commands,
                &SPAN_PARAMETER_QUOTE,
                false,
                Some(text),
            )?)
        } else if quoted && c == '"' {
            Some(scan_bash_span(
                input,
                i + 1,
                depth,
                ctx,
                commands,
                &SPAN_DOUBLE,
                false,
                Some(text),
            )?)
        } else {
            let mode = if quoted { Mode::Quoted } else { Mode::Word };
            scan_bash_unit(input, i, depth, ctx, commands, mode, false, Some(text))?
        };
        // Bash 3.2 ends a double-quoted parameter at an unquoted `}` inside `$(...)`.
        if let Some(unit) = unit {
            if quoted && input.starts_with("$(", i) && input.slice(i, unit + 1).contains('}') {
                return Err(O::CommandSubstitution);
            }
        }
        if subscript || (i == name_start && input.starts_with("${", i) && unit.is_some()) {
            let after = unit.map_or(0, |u| u + 1);
            colon = (after + input.sticky(&LINE_CONTINUATION_RE, after).unwrap_or(0)) as isize;
        }
        match unit {
            Some(unit) => index = unit as isize,
            None => bash_append_char(text, c),
        }
    }
    Err(O::CommandSubstitution)
}

pub(super) fn scan_bash_conditional(
    input: &Input,
    start: usize,
    depth: usize,
    ctx: &mut BashContext,
    commands: &mut Vec<CmdRef>,
) -> R<usize> {
    let mut words: Vec<BashText> = vec![];
    let mut text = BashText::default();
    let mut word_started = false;
    let mut has_word = false;
    let mut paren_depth: i64 = 0;
    let mut pattern_paren_depth: i64 = 0;
    fn flush(words: &mut Vec<BashText>, text: &mut BashText, has_word: &mut bool) {
        if !*has_word {
            return;
        }
        words.push(std::mem::take(text));
        *has_word = false;
    }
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
        if c == '\\' && input.is(i + 1, '\n') {
            index += 1;
            continue;
        }
        if !word_started {
            flush(&mut words, &mut text, &mut has_word);
        }
        let close = if !word_started && c == ']' {
            bash_operator(input, i, &["]]"])?
        } else {
            None
        };
        if close.is_some() && input.sticky(&BRACE_CLOSE_AHEAD_RE, i + 2).is_some() {
            if paren_depth != 0 {
                return Err(O::InvalidStructure);
            }
            // -v names a variable, -t in Zsh evaluates the descriptor, and arithmetic comparisons evaluate both operands.
            let dialect = ctx.dialect;
            let evaluated = (0..words.len()).any(|at| {
                let prev = if at > 0 {
                    Some(words[at - 1].word.as_str())
                } else {
                    None
                };
                let next = words.get(at + 1).map(|w| w.word.as_str());
                (prev == Some("-v")
                    && bash_evaluates_expansion(&words[at], Evaluation::Binding, ctx))
                    || (((dialect != Dialect::Bash && prev == Some("-t"))
                        || has(BASH_ARITHMETIC_COMPARISONS, prev.unwrap_or(""))
                        || has(BASH_ARITHMETIC_COMPARISONS, next.unwrap_or("")))
                        && bash_evaluates_expansion(&words[at], Evaluation::Arithmetic, ctx))
            });
            if evaluated {
                return Err(O::DynamicExecution);
            }
            return Ok(i + 1);
        }
        if !word_started && c == '#' {
            let Some(newline) = input.index_of_char('\n', i) else {
                return Err(O::InvalidStructure);
            };
            index = newline as isize;
            continue;
        }
        if c == ' ' || c == '\t' || c == '\n' {
            if pattern_paren_depth == 0 {
                word_started = false;
            }
            continue;
        }
        if c == ';' {
            return Err(O::InvalidStructure);
        }
        if c == '(' || c == ')' {
            if c == ')' && paren_depth == 0 {
                return Err(O::InvalidStructure);
            }
            let in_pattern = pattern_paren_depth > 0
                || (c == '('
                    && ["=", "==", "!=", "=~"]
                        .contains(&words.last().map(|w| w.word.as_str()).unwrap_or("")));
            paren_depth += if c == '(' { 1 } else { -1 };
            if in_pattern {
                pattern_paren_depth += if c == '(' { 1 } else { -1 };
                word_started = true;
                has_word = true;
                bash_append_char(&mut text, c);
                continue;
            }
            flush(&mut words, &mut text, &mut has_word);
            words.push(BashText {
                word: c.to_string(),
                ..Default::default()
            });
            word_started = false;
            continue;
        }
        let unit = scan_bash_unit(
            input,
            i,
            depth,
            ctx,
            commands,
            Mode::Word,
            true,
            Some(&mut text),
        )?;
        if let Some(unit) = unit {
            index = unit as isize;
        }
        if unit.is_none() && pattern_paren_depth == 0 && "&|<>".contains(c) {
            flush(&mut words, &mut text, &mut has_word);
            words.push(BashText {
                word: c.to_string(),
                ..Default::default()
            });
            word_started = false;
            continue;
        }
        word_started = true;
        has_word = true;
        if unit.is_none() {
            bash_append_char(&mut text, c);
        }
    }
    Err(O::InvalidStructure)
}

pub(super) fn scan_bash_array_or_pattern(
    input: &Input,
    start: usize,
    depth: usize,
    ctx: &mut BashContext,
    commands: &mut Vec<CmdRef>,
    mode: ListMode,
) -> R<usize> {
    if depth > MAX_SUBSTITUTION_DEPTH {
        return Err(O::CommandSubstitution);
    }
    // Array elements bind variables, so their decoded text is a subscript sink.
    let mut text = if mode == ListMode::Array {
        Some(BashText::default())
    } else {
        None
    };
    let mut word_started = false;
    let len = input.len();
    let mut index = start as isize;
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
        if c == '\\' && input.is(i + 1, '\n') {
            index += 1;
            continue;
        }
        if let Some(text) = text.as_mut() {
            if c == ')' || c == ' ' || c == '\t' || c == '\n' {
                bash_evaluates_expansion(text, Evaluation::Deferred, ctx);
                text.literal.clear();
                text.output.clear();
            }
        }
        if c == ')' {
            return Ok(i);
        }
        if mode == ListMode::Array && !word_started && c == '#' {
            let Some(newline) = input.index_of_char('\n', i) else {
                return Err(O::CommandSubstitution);
            };
            index = newline as isize;
            continue;
        }
        if c == ' ' || c == '\t' || (mode == ListMode::Array && c == '\n') {
            word_started = false;
            continue;
        }
        if mode == ListMode::Array && word_started && c == '(' && ctx.dialect == Dialect::Zsh {
            if let Some(length) = input.sticky(&ZSH_GLOB_QUALIFIER_RE, i) {
                let end = i + length - 1;
                if let Some(text) = text.as_mut() {
                    text.literal.push_str(input.slice(i, end + 1));
                }
                index = end as isize;
                continue;
            }
        }
        // Array elements are globbed, where a parenthesized group can be a Zsh glob qualifier.
        if c == '\n' || c == ';' || c == '&' || (mode == ListMode::Array && (c == '|' || c == '('))
        {
            return Err(O::CommandSubstitution);
        }
        word_started = true;
        let unit = if mode == ListMode::Array && c == '=' && input.is(i + 1, '(') {
            Some(scan_bash_nested(
                input,
                i + 2,
                depth,
                ctx,
                commands,
                Close::Paren,
                None,
            )?)
        } else if c == '(' {
            Some(scan_bash_array_or_pattern(
                input,
                i,
                depth + 1,
                ctx,
                commands,
                mode,
            )?)
        } else if c == '[' {
            Some(scan_bash_subscript(
                input,
                i + 1,
                depth,
                ctx,
                commands,
                &SPAN_SUBSCRIPT,
            )?)
        } else {
            scan_bash_unit(
                input,
                i,
                depth,
                ctx,
                commands,
                Mode::Word,
                false,
                text.as_mut(),
            )?
        };
        match unit {
            Some(unit) => index = unit as isize,
            None => {
                if let Some(text) = text.as_mut() {
                    text.literal.push(c);
                }
            }
        }
    }
    Err(O::CommandSubstitution)
}
