//! Word-unit scanning: quoting modes and spans, `$`/backtick substitutions, arithmetic, and ANSI-C
//! `$'...'` quotes.

use super::expansion::scan_bash_parameter;
use super::list::scan_bash;
use super::{
    BASH_ESCAPE_RE, BASH_EXPANSION_RE, BashContext, BashText, Close, Evaluation,
    LINE_CONTINUATION_RE, NOFORK_OPEN_RE, RE_ARITH_QUOTE_REJECT, RE_ARITH_SINK, RE_BANG_PARAM,
    RE_DOLLAR_QUOTE_POSIX, RE_OPEN_CHARS, ZSH_GLOB_MODIFIER_RE, ZSH_QUOTED_FLAG_ARG_RE,
    ZSH_SAFE_FLAGS_RE, ZSH_SUBSCRIPT_RE,
};
use crate::shell::scan::{
    CmdRef, Dialect, Input, MAX_SUBSTITUTION_DEPTH, O, OpaqueReason, R, js_trim, test,
};

// Word text is unquoted. Quoted text follows double-quote rules. Arithmetic text, including subscripts,
// expands like double-quoted text while its matcher still lets a backslash escape any character.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Word,
    Quoted,
    Arithmetic,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ListMode {
    Array,
    Pattern,
}

pub(super) struct Span {
    open: Option<char>,
    close: Option<char>,
    reject: &'static str,
    mode: Mode,
}

pub(super) static SPAN_DOUBLE: Span = Span {
    open: None,
    close: Some('"'),
    reject: "",
    mode: Mode::Quoted,
};
pub(super) static SPAN_HEREDOC: Span = Span {
    open: None,
    close: None,
    reject: "",
    mode: Mode::Quoted,
};
// Bash rereads `((...))` it cannot parse as arithmetic, such as text with a comment, as nested subshells.
pub(super) static SPAN_ARITHMETIC: Span = Span {
    open: Some('('),
    close: Some(')'),
    reject: ";#}",
    mode: Mode::Arithmetic,
};
pub(super) static SPAN_FOR_ARITHMETIC: Span = Span {
    open: Some('('),
    close: Some(')'),
    reject: "#}",
    mode: Mode::Arithmetic,
};
static SPAN_BRACKET_ARITHMETIC: Span = Span {
    open: None,
    close: Some(']'),
    reject: ";|&<>()[\n'\"\\#",
    mode: Mode::Arithmetic,
};
pub(super) static SPAN_SUBSCRIPT: Span = Span {
    open: Some('['),
    close: Some(']'),
    reject: "\"}",
    mode: Mode::Arithmetic,
};
static SPAN_QUOTED_SUBSCRIPT: Span = Span {
    open: Some('['),
    close: Some(']'),
    reject: "\"",
    mode: Mode::Quoted,
};
// Dash splits an assignment subscript at blanks and operators, so Bash and Zsh assignments diverge.
pub(super) static SPAN_ASSIGNMENT_SUBSCRIPT: Span = Span {
    open: Some('['),
    close: Some(']'),
    reject: " \t\n\r\u{0B}\u{0C};&|<>()",
    mode: Mode::Arithmetic,
};
// Single quotes are literal here in some shells and quoting in others.
static SPAN_ARITHMETIC_QUOTE: Span = Span {
    open: None,
    close: Some('\''),
    reject: "()[];\"}",
    mode: Mode::Quoted,
};
static SPAN_ARITHMETIC_DOUBLE: Span = Span {
    open: None,
    close: Some('"'),
    reject: "()[];}",
    mode: Mode::Quoted,
};
pub(super) static SPAN_PARAMETER_QUOTE: Span = Span {
    open: None,
    close: Some('\''),
    reject: "\"}[]",
    mode: Mode::Quoted,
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

/// `$$` followed by a quote: rejects spans that Zsh and Bash 3.2 would parse as ANSI-C quotes.
fn scan_double_dollar(input: &Input, index: usize, text: Option<&mut BashText>) -> R<usize> {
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

/// A `$'...'` ANSI-C quote in a word.
fn scan_ansi_quote_word(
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

/// A Zsh `$name[subscript]` reference; `n` is the length of the `$name` prefix.
#[allow(clippy::too_many_arguments)]
fn scan_zsh_subscript(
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

/// A `$'...'` ANSI-C quote inside arithmetic, then the rest of the arithmetic quote span.
fn scan_ansi_quote_arithmetic(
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

// Zsh flag groups such as ${(e)name} evaluate a value, and a modifier run with ~, such as $^~name or
// ${(f)~name}, globs it, which can run glob qualifier code.
fn zsh_evaluates(input: &Input, index: usize) -> bool {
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
pub(super) fn bash_evaluates_expansion(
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
pub(super) fn scan_bash_subscript(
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

#[allow(clippy::too_many_arguments)]
fn scan_bash_dollar_or_backtick(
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
pub(super) fn scan_bash_arithmetic(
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
pub(super) fn bash_ansi_quote(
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
