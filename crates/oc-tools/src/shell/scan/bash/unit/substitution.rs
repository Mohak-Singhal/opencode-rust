//! `$`-expansions, backtick substitutions, arithmetic and subscripts.

use super::super::expansion::scan_bash_parameter;
use super::super::list::scan_bash;
use super::super::{
    BASH_ESCAPE_RE, BASH_EXPANSION_RE, BashContext, BashText, Close, Evaluation,
    LINE_CONTINUATION_RE, NOFORK_OPEN_RE, RE_ARITH_SINK, RE_BANG_PARAM, RE_OPEN_CHARS,
    ZSH_GLOB_MODIFIER_RE, ZSH_QUOTED_FLAG_ARG_RE, ZSH_SAFE_FLAGS_RE,
};
use crate::shell::scan::{CmdRef, Dialect, Input, MAX_SUBSTITUTION_DEPTH, O, R, js_trim, test};

use super::{
    Mode, SPAN_ARITHMETIC, SPAN_BRACKET_ARITHMETIC, SPAN_QUOTED_SUBSCRIPT, SPAN_SUBSCRIPT, Span,
    bash_operator, scan_bash_nested, scan_bash_span,
};

/// `$$` followed by a quote: rejects spans that Zsh and Bash 3.2 would parse as ANSI-C quotes.
pub(super) fn scan_double_dollar(
    input: &Input,
    index: usize,
    text: Option<&mut BashText>,
) -> R<usize> {
    let quote_start = index + 2 + input.sticky(&LINE_CONTINUATION_RE, index + 2).unwrap_or(0);
    if input.is(quote_start, '\'') {
        let Some(next_quote) = input.index_of_char('\'', quote_start + 1) else {
            return Err(O::UnterminatedQuote);
        };
        // Zsh and Bash 3.2 inside ${...} can parse $$'...' with ANSI-C escapes while Bash 5/Dash treat $$ as PID.
        if input.slice(quote_start + 1, next_quote).contains('\\')
            && input.includes("'", next_quote + 1)
        {
            return Err(O::UnterminatedQuote);
        }
    }
    if let Some(text) = text {
        text.word.push_str("$$");
    }
    Ok(index + 1)
}

/// A Zsh `$name[subscript]` reference; `n` is the length of the `$name` prefix.
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_zsh_subscript(
    input: &Input,
    index: usize,
    n: usize,
    depth: usize,
    ctx: &mut BashContext,
    commands: &mut Vec<CmdRef>,
    mode: Mode,
    mut text: Option<&mut BashText>,
) -> R<usize> {
    let bracket = index + n;
    let mut subscript = BashText::default();
    let span = if mode == Mode::Quoted {
        &SPAN_QUOTED_SUBSCRIPT
    } else {
        &SPAN_SUBSCRIPT
    };
    let end = scan_bash_span(
        input,
        bracket,
        depth,
        ctx,
        commands,
        span,
        false,
        Some(&mut subscript),
    )?;
    ctx.sink_bracket = true;
    if bash_evaluates_expansion(&subscript, Evaluation::Arithmetic, ctx) {
        return Err(O::DynamicExecution);
    }
    if let Some(text) = text.as_deref_mut() {
        text.word.push_str(input.slice(index, bracket));
        text.word.push_str(&subscript.word);
        text.word.push(']');
    }
    Ok(end)
}

// Zsh flag groups such as ${(e)name} evaluate a value, and a modifier run with ~, such as $^~name or
// ${(f)~name}, globs it, which can run glob qualifier code.
pub(super) fn zsh_evaluates(input: &Input, index: usize) -> bool {
    let mut at = index + 1;
    if input.starts_with("{\\\n", at) {
        return true;
    }
    if input.is(at, '{') && input.is(at + 1, '(') {
        match input.sticky(&ZSH_SAFE_FLAGS_RE, index) {
            None => return true,
            Some(n) => at = index + n,
        }
    }
    if input.is(at, '{') {
        at += 1;
    }
    input.sticky(&ZSH_GLOB_MODIFIER_RE, at).is_some()
}

// Arithmetic evaluation expands `name[subscript]` again, so a literal expansion in text the shell evaluates as
// arithmetic can run. See upstream for the full rationale.
pub(in super::super) fn bash_evaluates_expansion(
    text: &BashText,
    evaluation: Evaluation,
    ctx: &mut BashContext,
) -> bool {
    let combined = format!("{} {}", text.literal, text.output);
    let has_expansion = test(&BASH_EXPANSION_RE, &combined);
    // Escapes reach the value through $'...' or a substitution's printf, echo -e, or tr.
    let has_escape = test(&BASH_ESCAPE_RE, &combined);
    if has_expansion || has_escape || text.literal.contains(['$', '`']) {
        ctx.bound_dollar = true;
    }
    if has_expansion || has_escape || test(&RE_OPEN_CHARS, &text.literal) {
        ctx.bound_open = true;
    }
    // A substitution's output can hold `[` that the script never spells (printf '\x5b', tr, base64 -d).
    if has_expansion || has_escape || !js_trim(&text.output).is_empty() || combined.contains('[') {
        ctx.bound_bracket = true;
    }
    if evaluation == Evaluation::Deferred {
        return false;
    }
    if text.word.contains('[') || combined.contains('[') {
        ctx.sink_bracket = true;
    }
    let sink = if evaluation == Evaluation::Arithmetic {
        test(&RE_ARITH_SINK, &text.word)
    } else {
        text.word.contains('$') || combined.contains('[')
    };
    if sink {
        ctx.variable_sink = true;
    }
    if evaluation == Evaluation::Arithmetic {
        return has_expansion;
    }
    combined.contains('[') && has_expansion
}

// Scans a subscript after its `[`; indexed arrays evaluate it as arithmetic.
pub(in super::super) fn scan_bash_subscript(
    input: &Input,
    start: usize,
    depth: usize,
    ctx: &mut BashContext,
    commands: &mut Vec<CmdRef>,
    span: &Span,
) -> R<usize> {
    let mut text = BashText::default();
    let end = scan_bash_span(
        input,
        start,
        depth,
        ctx,
        commands,
        span,
        false,
        Some(&mut text),
    )?;
    ctx.sink_bracket = true;
    if bash_evaluates_expansion(&text, Evaluation::Arithmetic, ctx) {
        return Err(O::DynamicExecution);
    }
    Ok(end)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn scan_bash_dollar_or_backtick(
    input: &Input,
    start: usize,
    depth: usize,
    ctx: &mut BashContext,
    commands: &mut Vec<CmdRef>,
    quoted: bool,
    allow_bracket: bool,
    text: Option<&mut BashText>,
) -> R<usize> {
    if depth >= MAX_SUBSTITUTION_DEPTH {
        return Err(O::CommandSubstitution);
    }
    if input.is(start, '`') {
        return scan_bash_backtick(input, start, depth + 1, ctx, commands, quoted, text);
    }
    if input.starts_with("$((", start) {
        if let Some(end) =
            scan_bash_arithmetic(input, start + 3, depth + 1, ctx, commands, &SPAN_ARITHMETIC)?
        {
            return Ok(end);
        }
    }
    if input.starts_with("$(", start) {
        return scan_bash_nested(input, start + 2, depth, ctx, commands, Close::Paren, text);
    }
    if let Some(n) = input.sticky(&NOFORK_OPEN_RE, start) {
        return scan_bash_nested(input, start + n, depth, ctx, commands, Close::Nofork, text);
    }
    if input.starts_with("${", start) {
        // Literal text in parameter words reaches the enclosing word's value.
        let mut parameter = BashText::default();
        let end = scan_bash_parameter(
            input,
            start + 2,
            depth + 1,
            ctx,
            commands,
            quoted,
            &mut parameter,
        );
        // ${!name} and Zsh ${(P)name} evaluate the subscript in the referenced name.
        let indirect = test(&RE_BANG_PARAM, input.slice_from(start + 2))
            || (ctx.dialect != Dialect::Bash
                && input.is(start + 2, '(')
                && input.sticky(&ZSH_SAFE_FLAGS_RE, start).is_some_and(|n| {
                    let flags = input.slice(start + 3, start + n - 1);
                    ZSH_QUOTED_FLAG_ARG_RE.replace_all(flags, "").contains('P')
                }));
        if indirect {
            ctx.variable_sink = true;
            if bash_evaluates_expansion(&parameter, Evaluation::Binding, ctx) {
                return Err(O::DynamicExecution);
            }
        }
        if let Some(text) = text {
            text.literal.push_str(&parameter.literal);
            text.output.push_str(&parameter.output);
        }
        return end;
    }
    // Dash leaves `$[` literal, which splits words differently; Bash and Zsh always read arithmetic.
    if !allow_bracket && ctx.dialect == Dialect::Posix {
        return Err(O::CommandSubstitution);
    }
    let mut expression = BashText::default();
    let end = scan_bash_span(
        input,
        start + 2,
        depth + 1,
        ctx,
        commands,
        &SPAN_BRACKET_ARITHMETIC,
        true,
        Some(&mut expression),
    );
    if end.is_ok() && bash_evaluates_expansion(&expression, Evaluation::Arithmetic, ctx) {
        return Err(O::DynamicExecution);
    }
    end
}

// Scans the text of ((...)) after its opening parentheses. Returns None when the text closes with a single
// parenthesis, which makes it a nested subshell instead.
pub(in super::super) fn scan_bash_arithmetic(
    input: &Input,
    start: usize,
    depth: usize,
    ctx: &mut BashContext,
    commands: &mut Vec<CmdRef>,
    span: &Span,
) -> R<Option<usize>> {
    let mut arithmetic: Vec<CmdRef> = vec![];
    let mut text = BashText::default();
    let Ok(end) = scan_bash_span(
        input,
        start,
        depth,
        ctx,
        &mut arithmetic,
        span,
        true,
        Some(&mut text),
    ) else {
        return Err(O::InvalidStructure);
    };
    let close = bash_operator(input, end, &["))"])?;
    if close.is_none() {
        return Ok(None);
    }
    if bash_evaluates_expansion(&text, Evaluation::Arithmetic, ctx) {
        return Err(O::DynamicExecution);
    }
    commands.extend(arithmetic);
    Ok(Some(end + 1))
}

fn scan_bash_backtick(
    input: &Input,
    start: usize,
    depth: usize,
    ctx: &mut BashContext,
    commands: &mut Vec<CmdRef>,
    quoted: bool,
    text: Option<&mut BashText>,
) -> R<usize> {
    let mut source = String::new();
    let mut index = start + 1;
    while index < input.len() {
        ctx.remaining -= 1;
        if ctx.remaining < 0 {
            return Err(O::InvalidStructure);
        }
        let c = input.chars[index];
        if c == '`' {
            let inner = Input::new(&source);
            return match scan_bash(&inner, 0, depth, ctx, None, None, text) {
                Err(_) => Err(O::CommandSubstitution),
                Ok((inner, _)) => {
                    commands.extend(inner);
                    Ok(index)
                }
            };
        }
        let next = input.at(index + 1).unwrap_or('\0');
        if c == '\\' && ("$`\\\n".contains(next) || (quoted && next == '"')) {
            index += 1;
            if next != '\n' {
                source.push(next);
            }
            index += 1;
            continue;
        }
        source.push(c);
        index += 1;
    }
    Err(O::CommandSubstitution)
}
