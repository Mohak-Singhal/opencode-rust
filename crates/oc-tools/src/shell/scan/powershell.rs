//! PowerShell command scanning.

use std::collections::HashSet;
use std::sync::LazyLock;

use fancy_regex::Regex;

use super::{
    Command, Input, MAX_INPUT_LENGTH, MAX_SUBSTITUTION_DEPTH, O, R, ScanOutcome, js, js_space,
    js_trim, js_trim_end, re, sticky, test, utf16_len,
};

mod lexical;
use lexical::{
    PsRedirect, powershell_braced_variable, powershell_escape, powershell_here_string,
    powershell_redirect, powershell_stop_parsing, powershell_sub_expression,
};

const PS_WS_NO_NEWLINE: &str =
    r"[\t\x0B\x0C \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]";

regex!(POWERSHELL_STOP_PARSING_RE, sticky r"--%(?=$|[\s;|&(){}])");
regex!(
    POWERSHELL_PARAMETER_COLON_RE,
    r"^-[\p{L}\p{Nl}_?][\p{L}\p{Nl}\d_?-]*:$"
);
regex!(POWERSHELL_MERGE_REDIRECT_RE, sticky r"\d>&");
regex!(POWERSHELL_LABEL_RE, sticky r"(?i):[A-Za-z_]\w*(?=\s*(?:while|for|foreach|do|switch)(?=$|[\s&(),;{|}]))");
regex!(POWERSHELL_KEYWORD_RE, sticky r"[A-Za-z]+(?=$|[\s&(),;{|}])");
regex!(POWERSHELL_FOREACH_RE, sticky r"(?i)foreach\s*\(");
regex!(POWERSHELL_PARAM_RE, sticky r"(?i)param\s*\(");
regex!(POWERSHELL_IN_RE, sticky r"(?i)in(?=$|[\s&(),;{|}])");
regex!(POWERSHELL_AT_OPENER_RE, sticky r#"[({'"\p{L}\p{Nl}\d_?]"#);
regex!(POWERSHELL_INDEXABLE_VAR_RE, sticky r"(?::[\p{L}\p{Nl}\d_?]+|[\p{L}\p{Nl}\d_][\p{L}\p{Nl}\d_?]*)");
static POWERSHELL_HERE_HEADER_RE: LazyLock<Regex> =
    LazyLock::new(|| sticky(&format!(r#"@['"]{PS_WS_NO_NEWLINE}*(?:\r\n|\r|\n)"#)));
regex!(POWERSHELL_UNICODE_ESCAPE_RE, sticky r"(?i)u\{([0-9a-f]{1,6})\}");
regex!(
    POWERSHELL_EXPRESSION_RE,
    sticky r"(?i)(?:!*(?:\+\+|--|[+-])?\$(?:\{|(?:\?|\$|\^)(?=$|[\s;|&(){},#>])|:[\p{L}\p{Nl}\d_?]+|[\p{L}\p{Nl}\d_][\p{L}\p{Nl}\d_?]*(?::[\p{L}\p{Nl}\d_?]+)?)|!(?![\p{L}\p{Nl}_.\d])|\+(?![=\p{L}\p{Nl}_.\d])|--(?!=)|-(?![=\p{L}\p{Nl}\d_?.])|,(?!\s*$)|!*[+-]?(?:0[xX][\da-fA-F]+|0[bB][01]+|(?:\d+(?:\.(?!\.)\d*|(?!\.(?!\.)))|\.\d+)(?:[eE][+-]?\d+)?)(?:[dDlLnN]|[uU][sSyYlL]?|[sSyY])?(?:[kKmMgGtTpP][bB])?(?=$|[\s!#%&()*+,\-/.;<=>\]|{}])|-(?:not|bnot|join|[ic]?split)(?![\p{L}\p{Nl}]))"
);
regex!(RE_PS_TYPE_WORD, r"^[\p{L}\p{Nl}_][\p{L}\p{Nl}\d_.#+`\\]*$");
regex!(RE_PS_VARIABLE_CHAR, r"^[\p{L}\p{Nl}\d_:?]$");
regex!(RE_PS_MEMBER_CHAR, r"^[\p{L}\p{Nl}\d_]$");
regex!(RE_PS_REDIRECT, r"^(?:(?:[1-6]|\*)?>>?|[2-6*]>&1)$");

fn ps_escape_char(c: char) -> Option<char> {
    Some(match c {
        '0' => '\0',
        'a' => '\x07',
        'b' => '\x08',
        'e' => '\x1b',
        'f' => '\x0c',
        'n' => '\n',
        'r' => '\r',
        't' => '\t',
        'v' => '\x0b',
        _ => return None,
    })
}

struct Budget {
    remaining: i64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Clause {
    Member,
    Block,
    If,
    Try,
    Clause,
    Switch,
    Paren,
    Do,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Indexable {
    No,
    Variable,
    Closed,
    Member,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hash {
    False,
    True,
    Clause,
    Switch,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum After {
    Do,
    If,
    Try,
}

type Skipped = HashSet<usize>;

fn skip(skipped: Option<&Skipped>, index: usize) -> bool {
    skipped.is_some_and(|s| s.contains(&index))
}

fn ends_dot_colon(word: &str) -> bool {
    word.ends_with('.') || word.ends_with(':')
}

fn space_at(input: &Input, index: usize) -> bool {
    input.at(index).is_some_and(js_space)
}

fn char_test(regex: &Regex, c: char) -> bool {
    let mut buffer = [0u8; 4];
    test(regex, c.encode_utf8(&mut buffer))
}

pub fn scan_powershell(input: &str) -> ScanOutcome {
    if utf16_len(input) > MAX_INPUT_LENGTH {
        return ScanOutcome::Opaque(O::InvalidStructure);
    }
    // PowerShell's Unicode quotes, dashes, and whitespace differ from JavaScript's token rules.
    if input.chars().any(|c| {
        matches!(c, '\0' | '\u{85}' | '\u{2013}'..='\u{2015}' | '\u{2018}'..='\u{201e}' | '\u{feff}')
    }) {
        return ScanOutcome::Opaque(O::InvalidStructure);
    }
    let input = Input::new(input);
    let mut budget = Budget {
        remaining: (MAX_INPUT_LENGTH * MAX_SUBSTITUTION_DEPTH) as i64,
    };
    match scan_powershell_list(&input, 0, 0, &mut budget, None, Hash::False, None) {
        Err(reason) => ScanOutcome::Opaque(reason),
        Ok((commands, _)) => ScanOutcome::Scanned(commands),
    }
}

struct Ps<'a> {
    input: &'a Input,
    commands: Vec<Command>,
    nested_commands: Vec<Command>,
    words: Vec<String>,
    raw_words: Vec<String>,
    word_ends: Vec<usize>,
    initial_expression: bool,
    initial_clause: Option<Clause>,
    segment: usize,
    word: String,
    started: bool,
    word_start: usize,
    expression: bool,
    clause: Option<Clause>,
    after: Option<After>,
    indexable: Indexable,
    member_chain_start: Option<usize>,
    has_member_access: bool,
    has_file_redirect: bool,
    stop_parsing: bool,
    command_end: usize,
    statement_head: bool,
    invalid: bool,
    redirect_target: bool,
    dangling: bool,
    invocation: bool,
}

impl Ps<'_> {
    fn reset_member(&mut self) {
        self.indexable = Indexable::No;
        self.member_chain_start = None;
        self.has_member_access = false;
    }

    /// Whether the previous token ends in a member operator (`.` or `:`) after a member access.
    fn dynamic_member(&self) -> bool {
        self.indexable == Indexable::Member && ends_dot_colon(&self.previous())
    }

    fn finish_word(&mut self, end: usize) {
        if !self.started {
            return;
        }
        // Generic tokens can spell stop-parsing with escapes or embedded quotes; literal strings cannot.
        let last_raw = self.raw_words.last().map(String::as_str).unwrap_or("");
        if self.word == "--%"
            && !self.words.is_empty()
            && !self.expression
            && self.clause.is_none()
            && !self.redirect_target
            && !matches!(self.input.at(self.word_start), Some('\'' | '"'))
            && !last_raw.ends_with(',')
            && !test(&POWERSHELL_PARAMETER_COLON_RE, last_raw)
        {
            self.stop_parsing = true;
        }
        if !self.redirect_target {
            if self.words.is_empty() && !self.invocation {
                self.segment = self.word_start;
            }
            self.words.push(std::mem::take(&mut self.word));
            self.raw_words
                .push(self.input.slice(self.word_start, end).to_string());
            self.word_ends.push(end);
            self.dangling = false;
        }
        self.command_end = end;
        self.redirect_target = false;
        self.word.clear();
        self.started = false;
    }

    fn finish_command(&mut self, end: usize, required: bool) {
        self.finish_word(end);
        if !self.words.is_empty()
            && ((!self.expression && self.clause.is_none()) || self.has_file_redirect)
        {
            let input = self.input;
            let resource = js_trim_end(input.slice(self.segment, self.command_end)).to_string();
            let base = input.byte[self.segment.min(input.len())];
            let word_ends = self
                .word_ends
                .iter()
                .map(|&value| input.byte[value.min(input.len())].saturating_sub(base))
                .collect();
            self.commands.push(Command {
                resource,
                words: self.words.clone(),
                raw_words: self.raw_words.clone(),
                word_ends: Some(word_ends),
                statement_head: self.statement_head
                    && !self.invocation
                    && !self.expression
                    && self.clause.is_none(),
                ..Default::default()
            });
        } else if (!self.expression && self.clause.is_none() && self.invocation)
            || (required && self.words.is_empty() && self.nested_commands.is_empty())
            || (self.clause.is_some() && self.clause != Some(Clause::Member))
        {
            self.invalid = true;
        }
        if self.redirect_target {
            self.invalid = true;
        }
        let nested = std::mem::take(&mut self.nested_commands);
        self.commands.extend(nested);
        self.words.clear();
        self.raw_words.clear();
        self.word_ends.clear();
        self.redirect_target = false;
        self.has_file_redirect = false;
        self.invocation = false;
        self.expression = self.initial_expression;
        self.clause = self.initial_clause;
        self.after = None;
        self.reset_member();
        self.stop_parsing = false;
    }

    fn previous(&self) -> String {
        if self.started {
            self.word.clone()
        } else {
            self.words.last().cloned().unwrap_or_default()
        }
    }
}

/// The characters per iteration of the scan loop, read before any state changes.
#[derive(Clone, Copy)]
struct Step {
    i: usize,
    c: char,
    next: Option<char>,
    in_expression: bool,
    at_boundary: bool,
}

/// What the scan loop does after a step.
enum Flow {
    Next,
    Break,
}

/// One `scan_powershell_list` call: the command state plus the loop's cursor and open quote.
struct Scan<'a> {
    s: Ps<'a>,
    depth: usize,
    budget: &'a mut Budget,
    close: Option<char>,
    hash: Hash,
    skipped: Option<&'a Skipped>,
    quote: Option<char>,
    /// The open quote started its own token (so its close ends the word).
    standalone: bool,
    index: isize,
}

fn scan_powershell_list(
    input: &Input,
    start: usize,
    depth: usize,
    budget: &mut Budget,
    close: Option<char>,
    hash: Hash,
    skipped: Option<&Skipped>,
) -> R<(Vec<Command>, usize)> {
    if depth >= MAX_SUBSTITUTION_DEPTH || budget.remaining < 0 {
        return Err(O::InvalidStructure);
    }
    let initial_expression = hash == Hash::True || hash == Hash::Clause;
    let initial_clause = if hash == Hash::Clause || hash == Hash::Switch {
        Some(Clause::Member)
    } else {
        None
    };
    let s = Ps {
        input,
        commands: vec![],
        nested_commands: vec![],
        words: vec![],
        raw_words: vec![],
        word_ends: vec![],
        initial_expression,
        initial_clause,
        segment: start,
        word: String::new(),
        started: false,
        word_start: start,
        expression: initial_expression,
        clause: initial_clause,
        after: None,
        indexable: Indexable::No,
        member_chain_start: None,
        has_member_access: false,
        has_file_redirect: false,
        stop_parsing: false,
        command_end: start,
        statement_head: true,
        invalid: false,
        redirect_target: false,
        dangling: false,
        invocation: false,
    };
    let mut scan = Scan {
        s,
        depth,
        budget,
        close,
        hash,
        skipped,
        quote: None,
        standalone: false,
        index: start as isize - 1,
    };
    scan.run()?;
    let Scan {
        mut s,
        index,
        quote,
        ..
    } = scan;
    let end = index.max(0) as usize;
    if close.is_some() && input.at(end) != close {
        return Err(O::InvalidStructure);
    }
    if quote.is_some() {
        return Err(O::UnterminatedQuote);
    }
    s.finish_command(end, false);
    if s.redirect_target || s.invalid || s.dangling {
        return Err(O::InvalidStructure);
    }
    if s.commands
        .iter()
        .any(|command| command.words.first().is_none_or(String::is_empty))
    {
        return Err(O::DynamicCommandName);
    }
    Ok((s.commands, end))
}

impl Scan<'_> {
    fn run(&mut self) -> R<()> {
        let input = self.s.input;
        let len = input.len();
        loop {
            self.index += 1;
            if self.index as usize >= len {
                break;
            }
            let i = self.index as usize;
            self.budget.remaining -= 1;
            if self.budget.remaining < 0 {
                return Err(O::InvalidStructure);
            }
            if skip(self.skipped, i) {
                continue;
            }
            let s = &mut self.s;
            let c = input.chars[i];
            let next = input.at(i + 1);
            let in_expression = s.expression && !s.redirect_target;
            let at_boundary = !s.started || (!in_expression && s.word.ends_with(','));
            if !s.started {
                s.word_start = i;
            }
            let t = Step {
                i,
                c,
                next,
                in_expression,
                at_boundary,
            };
            match self.step(t)? {
                Flow::Next => continue,
                Flow::Break => break,
            }
        }
        Ok(())
    }

    /// One character, tried against each token kind in order.
    fn step(&mut self, t: Step) -> R<Flow> {
        if let Some(flow) = self.stop_parsing_text(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.quoted(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.open_quote(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.escape(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.stop_parsing_token(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.block_comment(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.line_comment(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.redirect(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.label(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.keyword(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.assignment(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.here_string(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.braced_variable(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.block(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.closer(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.invocation(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.whitespace(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.separator(t)? {
            return Ok(flow);
        }
        self.plain_char(t);
        Ok(Flow::Next)
    }

    /// Reads the rest of the statement as one verbatim argument after `--%`.
    fn stop_parsing_text(&mut self, t: Step) -> R<Option<Flow>> {
        let Step { i, .. } = t;
        let input = self.s.input;
        let s = &mut self.s;
        if s.stop_parsing {
            let stop = powershell_stop_parsing(input, i, self.skipped);
            let raw = input.slice(i, stop);
            let text = js_trim(raw);
            if !text.is_empty() {
                let offset = raw.chars().position(|c| !js_space(c)).unwrap_or(0);
                s.word_start = i + offset;
                s.word = text.to_string();
                s.started = true;
                let end = s.word_start + text.chars().count();
                s.finish_word(end);
            }
            s.stop_parsing = false;
            self.index = stop as isize - 1;
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }

    /// A character inside a quoted string.
    fn quoted(&mut self, t: Step) -> R<Option<Flow>> {
        let Step { i, c, next, .. } = t;
        let input = self.s.input;
        let s = &mut self.s;
        if let Some(q) = self.quote {
            let mut next_quote = i + 1;
            while skip(self.skipped, next_quote) {
                next_quote += 1;
            }
            if c == q && input.at(next_quote) == Some(q) {
                s.word.push(q);
                self.index = next_quote as isize;
            } else if c == q {
                self.quote = None;
                if self.standalone {
                    s.finish_word(i + 1);
                    s.indexable = Indexable::Closed;
                }
            } else if q == '"' && c == '`' {
                let Some((value, end)) = powershell_escape(input, i, false, self.skipped) else {
                    return Err(O::UnterminatedEscape);
                };
                s.word.push_str(&value);
                self.index = end as isize;
            } else if q == '"' && c == '$' && next == Some('{') {
                let Some(end) = powershell_braced_variable(input, i, self.skipped) else {
                    return Err(O::InvalidStructure);
                };
                s.word.push_str(input.slice(i, end + 1));
                self.index = end as isize;
            } else if q == '"' && c == '$' && next == Some('(') {
                let Some((sub_skipped, raw_end)) =
                    powershell_sub_expression(input, i + 2, false, self.budget, self.skipped)
                else {
                    return Err(O::InvalidStructure);
                };
                let (commands, result_end) = scan_powershell_list(
                    input,
                    i + 2,
                    self.depth + 1,
                    self.budget,
                    Some(')'),
                    Hash::False,
                    Some(&sub_skipped),
                )?;
                s.nested_commands.extend(commands);
                let end = match raw_end {
                    Some(raw) if raw > result_end => raw,
                    _ => result_end,
                };
                s.word.push_str(input.slice(i, end + 1));
                self.index = end as isize;
            } else {
                s.word.push(c);
            }
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }

    fn open_quote(&mut self, t: Step) -> R<Option<Flow>> {
        let Step {
            i, c, at_boundary, ..
        } = t;
        let s = &mut self.s;
        if c == '\'' || c == '"' {
            if !s.started && s.words.is_empty() && !s.invocation {
                s.expression = true;
            }
            self.quote = Some(c);
            let dynamic_member = s.dynamic_member();
            self.standalone = at_boundary || (s.expression && !s.redirect_target) || dynamic_member;
            if dynamic_member {
                s.has_member_access = true;
            } else if self.standalone {
                s.member_chain_start = Some(i);
                s.has_member_access = false;
            } else {
                s.reset_member();
            }
            s.started = true;
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }

    /// A backtick escape outside quotes.
    fn escape(&mut self, t: Step) -> R<Option<Flow>> {
        let Step {
            i,
            c,
            in_expression,
            at_boundary,
            ..
        } = t;
        let input = self.s.input;
        let s = &mut self.s;
        if c == '`' {
            let Some((value, end)) =
                powershell_escape(input, i, at_boundary || in_expression, self.skipped)
            else {
                return Err(O::UnterminatedEscape);
            };
            let raw_space = space_at(input, i + 1);
            if (in_expression || at_boundary) && s.started && raw_space {
                s.finish_word(i);
            } else if !at_boundary || !raw_space {
                // At a token boundary escaped whitespace is trivia, not a new argument.
                s.started = true;
                if !(s.indexable == Indexable::Member
                    && value.chars().any(|c| char_test(&RE_PS_MEMBER_CHAR, c)))
                {
                    s.reset_member();
                }
                s.word.push_str(&value);
            }
            self.index = end as isize;
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }

    /// The `--%` stop-parsing token itself.
    fn stop_parsing_token(&mut self, t: Step) -> R<Option<Flow>> {
        let Step { i, .. } = t;
        let input = self.s.input;
        let s = &mut self.s;
        if !s.started
            && !s.words.is_empty()
            && !s.expression
            && s.clause.is_none()
            && !s.redirect_target
            && input.sticky(&POWERSHELL_STOP_PARSING_RE, i).is_some()
        {
            s.word = "--%".to_string();
            s.started = true;
            s.finish_word(i + 3);
            self.index += 2;
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }

    fn block_comment(&mut self, t: Step) -> R<Option<Flow>> {
        let Step {
            i,
            c,
            next,
            in_expression,
            at_boundary,
        } = t;
        let input = self.s.input;
        let s = &mut self.s;
        if c == '<'
            && next == Some('#')
            && (at_boundary || in_expression || s.indexable == Indexable::Member)
        {
            let member_operator = s.indexable == Indexable::Member && ends_dot_colon(&s.previous());
            if s.started {
                s.finish_word(i);
            }
            let Some(end) = input.index_of("#>", i + 2) else {
                return Err(O::InvalidStructure);
            };
            if !member_operator {
                s.reset_member();
            }
            self.index = end as isize + 1;
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }

    /// A `#` comment: ends the current word or command, then skips to the end of the line.
    fn line_comment(&mut self, t: Step) -> R<Option<Flow>> {
        let Step {
            i,
            c,
            in_expression,
            at_boundary,
            ..
        } = t;
        let input = self.s.input;
        let s = &mut self.s;
        if c == '#'
            && (at_boundary
                || s.indexable == Indexable::Member
                || (in_expression && !(self.close == Some(']') && test(&RE_PS_TYPE_WORD, &s.word))))
        {
            let prev = s.previous();
            let member_operator = s.indexable == Indexable::Member && ends_dot_colon(&prev);
            if (s.clause.is_some() && s.clause != Some(Clause::Member))
                || prev.ends_with(',')
                || member_operator
            {
                s.finish_word(i);
            } else if !s.words.is_empty() || s.started || s.invocation {
                s.finish_command(i, false);
            }
            s.statement_head = !s.dangling;
            let newline = [input.index_of_char('\n', i), input.index_of_char('\r', i)]
                .into_iter()
                .flatten()
                .min();
            match newline {
                None => {
                    self.index = input.len() as isize;
                    return Ok(Some(Flow::Break));
                }
                Some(newline) => {
                    self.index = if input.is(newline, '\r') && input.is(newline + 1, '\n') {
                        newline + 1
                    } else {
                        newline
                    } as isize;
                    return Ok(Some(Flow::Next));
                }
            }
        }
        Ok(None)
    }

    fn redirect(&mut self, t: Step) -> R<Option<Flow>> {
        let Step {
            i,
            c,
            next,
            in_expression,
            ..
        } = t;
        let input = self.s.input;
        let s = &mut self.s;
        if in_expression && s.started && (c == '>' || (c == '*' && next == Some('>'))) {
            s.finish_word(i);
        }
        let redirect = if !s.started
            && (c == '>'
                || c == '*'
                || (c.is_ascii_digit()
                    && (!s.words.is_empty()
                        || input.sticky(&POWERSHELL_MERGE_REDIRECT_RE, i).is_some())))
        {
            powershell_redirect(input, i)
        } else {
            PsRedirect::None
        };
        match redirect {
            PsRedirect::Invalid => return Err(O::InvalidRedirect),
            PsRedirect::Op(redirect) => {
                if s.redirect_target
                    || s.words.is_empty()
                    || (s.clause.is_some() && s.clause != Some(Clause::Member))
                {
                    return Err(O::InvalidRedirect);
                }
                s.redirect_target = !redirect.contains('&');
                if s.redirect_target {
                    s.has_file_redirect = true;
                }
                s.reset_member();
                self.index += redirect.len() as isize - 1;
                s.command_end = self.index as usize + 1;
                return Ok(Some(Flow::Next));
            }
            PsRedirect::None => {}
        }
        Ok(None)
    }

    /// A loop label (`:name` before `while`/`for`/...).
    fn label(&mut self, t: Step) -> R<Option<Flow>> {
        let Step { i, c, .. } = t;
        let input = self.s.input;
        let s = &mut self.s;
        if !s.started
            && s.words.is_empty()
            && !s.invocation
            && !s.expression
            && s.clause.is_none()
            && c == ':'
        {
            if let Some(n) = input.sticky(&POWERSHELL_LABEL_RE, i) {
                self.index += n as isize - 1;
                return Ok(Some(Flow::Next));
            }
        }
        Ok(None)
    }

    /// A statement keyword that opens a clause.
    fn keyword(&mut self, t: Step) -> R<Option<Flow>> {
        let Step { i, c, .. } = t;
        let input = self.s.input;
        let s = &mut self.s;
        if !s.started
            && !s.invocation
            && s.clause.is_none()
            && (if s.words.is_empty() {
                !s.expression
            } else {
                s.words.iter().all(|w| w.starts_with('['))
            })
            && c.is_ascii_alphabetic()
        {
            let keyword = input
                .sticky(&POWERSHELL_KEYWORD_RE, i)
                .map(|n| input.slice(i, i + n).to_lowercase());
            if let Some(keyword) = keyword.as_deref() {
                let param =
                    || keyword == "param" && input.sticky(&POWERSHELL_PARAM_RE, i).is_some();
                let accept = if !s.words.is_empty() {
                    param() || keyword == "class" || keyword == "enum"
                } else {
                    param()
                        || (keyword == "foreach"
                            && input.sticky(&POWERSHELL_FOREACH_RE, i).is_some())
                        || (keyword == "until" && s.after == Some(After::Do))
                        || ((keyword == "else" || keyword == "elseif")
                            && s.after == Some(After::If))
                        || ((keyword == "catch" || keyword == "finally")
                            && s.after == Some(After::Try))
                        || [
                            "if",
                            "for",
                            "while",
                            "do",
                            "switch",
                            "function",
                            "filter",
                            "workflow",
                            "parallel",
                            "sequence",
                            "configuration",
                            "try",
                            "begin",
                            "process",
                            "end",
                            "clean",
                            "trap",
                            "class",
                            "enum",
                            "data",
                            "dynamicparam",
                            "using",
                            "break",
                            "continue",
                        ]
                        .contains(&keyword)
                };
                if accept {
                    s.expression = matches!(keyword, "class" | "enum" | "break" | "continue");
                    s.clause = Some(match keyword {
                        "using" | "break" | "continue" => Clause::Member,
                        "param" | "until" => Clause::Paren,
                        "while" if s.after == Some(After::Do) => Clause::Paren,
                        "do" => Clause::Do,
                        "if" | "elseif" => Clause::If,
                        "try" | "catch" => Clause::Try,
                        "switch" => Clause::Switch,
                        "class" | "enum" => Clause::Clause,
                        _ => Clause::Block,
                    });
                    s.after = None;
                    self.index += keyword.chars().count() as isize - 1;
                    return Ok(Some(Flow::Next));
                }
                if s.words.is_empty() && matches!(keyword, "return" | "throw" | "exit") {
                    s.after = None;
                    self.index += keyword.chars().count() as isize - 1;
                    return Ok(Some(Flow::Next));
                }
            }
        }
        Ok(None)
    }

    /// An assignment operator or the `in` of a `foreach (... in ...)`: what came before is not a command.
    fn assignment(&mut self, t: Step) -> R<Option<Flow>> {
        let Step {
            i,
            c,
            next,
            in_expression,
            ..
        } = t;
        let input = self.s.input;
        let s = &mut self.s;
        let assign = in_expression
            && s.clause.is_none()
            && (c == '=' || ("-+*/%".contains(c) && next == Some('=')));
        if assign
            || (in_expression
                && self.close == Some(')')
                && !s.started
                && input.sticky(&POWERSHELL_IN_RE, i).is_some())
        {
            if assign {
                s.finish_word(i);
            }
            s.words.clear();
            s.raw_words.clear();
            s.word_ends.clear();
            s.expression = false;
            s.has_file_redirect = false;
            s.reset_member();
            if !assign || c != '=' {
                self.index += 1;
            }
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }

    /// `@` at a token boundary: rejects unknown forms, scans here-strings.
    fn here_string(&mut self, t: Step) -> R<Option<Flow>> {
        let Step {
            i,
            c,
            next,
            at_boundary,
            ..
        } = t;
        let input = self.s.input;
        let s = &mut self.s;
        if at_boundary && c == '@' && input.sticky(&POWERSHELL_AT_OPENER_RE, i + 1).is_none() {
            return Err(O::InvalidStructure);
        }
        if at_boundary && c == '@' && (next == Some('\'') || next == Some('"')) {
            if s.started {
                s.finish_word(i);
            }
            s.word_start = i;
            let (commands, source, end) =
                powershell_here_string(input, i, self.depth, self.budget, self.skipped)?;
            if s.words.is_empty() && !s.invocation {
                s.expression = true;
            }
            s.nested_commands.extend(commands);
            s.word = source;
            s.started = true;
            self.index = end as isize;
            s.finish_word(end + 1);
            s.member_chain_start = Some(s.word_start);
            s.has_member_access = false;
            s.indexable = Indexable::Closed;
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }

    /// A `${...}` variable.
    fn braced_variable(&mut self, t: Step) -> R<Option<Flow>> {
        let Step {
            i,
            c,
            next,
            at_boundary,
            ..
        } = t;
        let input = self.s.input;
        let s = &mut self.s;
        if c == '$' && next == Some('{') {
            let Some(end) = powershell_braced_variable(input, i, self.skipped) else {
                return Err(O::InvalidStructure);
            };
            if !s.started && s.words.is_empty() && !s.invocation && self.hash != Hash::Switch {
                s.expression = true;
            }
            if s.dynamic_member() {
                s.indexable = Indexable::Closed;
                s.has_member_access = true;
            } else if at_boundary {
                s.member_chain_start = Some(i);
                s.has_member_access = false;
                s.indexable = Indexable::Closed;
            } else {
                s.reset_member();
            }
            s.word.push_str(input.slice(i, end + 1));
            s.started = true;
            self.index = end as isize;
            if s.expression && !s.redirect_target && !input.is(end + 1, '[') {
                s.finish_word(end + 1);
            }
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }

    /// A nested `$(`, `@(`, `@{`, `(`, `{` or `[` block, scanned recursively.
    fn block(&mut self, t: Step) -> R<Option<Flow>> {
        let Step {
            i,
            c,
            in_expression,
            at_boundary,
            ..
        } = t;
        let input = self.s.input;
        let s = &mut self.s;
        let opener = block_opener(s, t);
        if let Some(opener) = opener {
            let token_index = i;
            let open_char = input.chars[opener];
            let dynamic_member_opener = s.dynamic_member();
            let prior_indexable = s.indexable != Indexable::No;
            let is_method_call = c == '('
                && opener == token_index
                && s.member_chain_start.is_some()
                && ((s.indexable == Indexable::Member && s.started && !ends_dot_colon(&s.word))
                    || (s.indexable == Indexable::Closed && !s.started && s.has_member_access));
            let standalone_block = at_boundary || in_expression || c == '(' || open_char == '{';
            let block_close = match open_char {
                '(' => ')',
                '[' => ']',
                _ => '}',
            };
            let block_hash = if open_char == '[' || (c == '@' && open_char == '{') {
                Hash::True
            } else if s.clause == Some(Clause::Switch) && open_char == '{' {
                Hash::Switch
            } else if (s.clause == Some(Clause::Clause) && open_char == '{')
                || (self.close == Some(']') && c == '(' && s.started)
            {
                Hash::Clause
            } else {
                Hash::False
            };
            if s.started && (c == '{' || c == '(' || (c == '@' && at_boundary)) {
                s.finish_word(i);
                if s.stop_parsing {
                    self.index -= 1;
                    return Ok(Some(Flow::Next));
                }
                s.word_start = i;
            }
            if !s.started && s.words.is_empty() && !s.invocation {
                s.expression = true;
            }
            let (commands, end) = scan_powershell_list(
                input,
                opener + 1,
                self.depth + 1,
                self.budget,
                Some(block_close),
                block_hash,
                self.skipped,
            )?;
            s.nested_commands.extend(commands);
            s.started = true;
            s.word.push_str(input.slice(i, end + 1));
            self.index = end as isize;
            if let Some(chain_start) = s.member_chain_start.filter(|_| is_method_call) {
                s.finish_word(end + 1);
                let call_resource = input.slice(chain_start, end + 1).to_string();
                let head = input.slice(chain_start, opener).to_string();
                let args = input.slice(opener, end + 1).to_string();
                let word_ends = vec![head.len(), call_resource.len()];
                s.nested_commands.push(Command {
                    resource: call_resource,
                    words: vec![head.clone(), args.clone()],
                    raw_words: vec![head, args],
                    word_ends: Some(word_ends),
                    ..Default::default()
                });
                s.indexable = Indexable::Closed;
                s.has_member_access = false;
            } else if open_char == '[' {
                s.indexable = Indexable::Closed;
                if !prior_indexable {
                    s.member_chain_start = Some(token_index);
                }
                if !input.is(end + 1, '[') {
                    s.finish_word(end + 1);
                }
            } else if standalone_block {
                s.finish_word(end + 1);
                s.indexable = Indexable::Closed;
                if !dynamic_member_opener {
                    s.member_chain_start = Some(token_index);
                }
                s.has_member_access = dynamic_member_opener;
            }
            if (s.clause == Some(Clause::Paren) && c == '(')
                || (s.clause.is_some() && s.clause != Some(Clause::Paren) && c == '{')
            {
                let completed = match s.clause {
                    Some(Clause::Do) => Some(After::Do),
                    Some(Clause::If) => Some(After::If),
                    Some(Clause::Try) => Some(After::Try),
                    _ => None,
                };
                s.clause = Some(Clause::Member);
                s.finish_command(end + 1, false);
                s.after = completed;
            }
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }

    fn closer(&mut self, t: Step) -> R<Option<Flow>> {
        let Step {
            c, in_expression, ..
        } = t;
        if Some(c) == self.close {
            return Ok(Some(Flow::Break));
        }
        if c == '}' || c == ')' || (c == ']' && in_expression) {
            return Err(O::InvalidStructure);
        }
        Ok(None)
    }

    /// The `&` or `.` invocation operator at the start of a command.
    fn invocation(&mut self, t: Step) -> R<Option<Flow>> {
        let Step { i, c, next, .. } = t;
        let s = &mut self.s;
        if !s.started
            && s.words.is_empty()
            && ((c == '&' && next != Some('&'))
                || (c == '.' && next.is_none_or(|n| js_space(n) || "\"'$(),;{|}&".contains(n))))
        {
            if s.invocation {
                return Err(O::InvalidStructure);
            }
            s.segment = i;
            s.invocation = true;
            s.after = None;
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }

    fn whitespace(&mut self, t: Step) -> R<Option<Flow>> {
        let Step { i, c, .. } = t;
        let s = &mut self.s;
        if js_space(c) && c != '\n' && c != '\r' {
            let member_operator = s.dynamic_member();
            s.finish_word(i);
            if !member_operator {
                s.reset_member();
            }
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }

    /// A statement or pipeline separator.
    fn separator(&mut self, t: Step) -> R<Option<Flow>> {
        let Step { i, c, next, .. } = t;
        let s = &mut self.s;
        let separator: Option<&str> = if c == '\r' && next == Some('\n') {
            Some("\r\n")
        } else if c == '&' && next == Some('&') {
            Some("&&")
        } else if c == '|' && next == Some('|') {
            Some("||")
        } else {
            match c {
                ';' => Some(";"),
                '|' => Some("|"),
                '&' => Some("&"),
                '\n' => Some("\n"),
                '\r' => Some("\r"),
                _ => None,
            }
        };
        if let Some(separator) = separator {
            if self.close == Some(']') && [";", "|", "||", "&&", "&"].contains(&separator) {
                return Err(O::InvalidStructure);
            }
            if separator == "\n" || separator == "\r" || separator == "\r\n" {
                let prev = s.previous();
                let member_operator = s.indexable == Indexable::Member && ends_dot_colon(&prev);
                if (s.clause.is_some() && s.clause != Some(Clause::Member))
                    || prev.ends_with(',')
                    || member_operator
                {
                    s.finish_word(i);
                    self.index += separator.len() as isize - 1;
                    if !member_operator {
                        s.reset_member();
                    }
                    return Ok(Some(Flow::Next));
                }
                if !s.started && s.words.is_empty() && !s.invocation {
                    self.index += separator.len() as isize - 1;
                    s.reset_member();
                    return Ok(Some(Flow::Next));
                }
            }
            let required = s.dangling || ![";", "\n", "\r", "\r\n"].contains(&separator);
            s.finish_command(i, required);
            s.dangling = ![";", "&", "\n", "\r", "\r\n"].contains(&separator);
            s.statement_head = !s.dangling;
            self.index += separator.len() as isize - 1;
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }

    /// Any other character: part of the current word.
    fn plain_char(&mut self, t: Step) {
        let Step { i, c, .. } = t;
        let input = self.s.input;
        let s = &mut self.s;
        if !s.started
            && s.words.is_empty()
            && !s.invocation
            && self.hash != Hash::Switch
            && input.sticky(&POWERSHELL_EXPRESSION_RE, i).is_some()
        {
            s.expression = true;
        }
        self.track_member(t);
        let s = &mut self.s;
        s.after = None;
        s.started = true;
        s.dangling = false;
        s.word.push(c);
    }

    /// Advances the member-access state (`$x.y`, `[t]::m`, `(...)?.z`) by one plain character.
    fn track_member(&mut self, t: Step) {
        let Step {
            i,
            c,
            next,
            in_expression,
            at_boundary,
        } = t;
        let input = self.s.input;
        let s = &mut self.s;
        let next_space = next.is_some_and(js_space);
        let after_next = input.at(i + 2);
        let after_next_space = after_next.is_some_and(js_space);
        let prev_member = s.dynamic_member();
        if (at_boundary || prev_member) && c == '$' {
            if input.sticky(&POWERSHELL_INDEXABLE_VAR_RE, i + 1).is_some() {
                if prev_member {
                    s.has_member_access = true;
                } else {
                    s.member_chain_start = Some(i);
                    s.has_member_access = false;
                }
                s.indexable = Indexable::Variable;
            } else {
                s.reset_member();
            }
        } else if s.indexable == Indexable::Closed {
            s.indexable = if (c == '.' && next != Some('.') && (!next_space || in_expression))
                || (!s.started && c == ':' && next == Some(':'))
                || (!s.started
                    && c == '?'
                    && next == Some('.')
                    && after_next != Some('.')
                    && (!after_next_space || in_expression))
            {
                Indexable::Member
            } else if !s.started && c == '?' && next == Some('[') {
                Indexable::Closed
            } else {
                Indexable::No
            };
            if s.indexable == Indexable::Member {
                s.has_member_access = true;
            } else if s.indexable == Indexable::No {
                s.reset_member();
            }
        } else if s.indexable == Indexable::Variable {
            s.indexable = if (c == '.' && next != Some('.') && (!next_space || in_expression))
                || (c == ':' && next == Some(':'))
            {
                Indexable::Member
            } else if (c == '.' && next == Some('.')) || !char_test(&RE_PS_VARIABLE_CHAR, c) {
                Indexable::No
            } else {
                Indexable::Variable
            };
            if s.indexable == Indexable::Member {
                s.has_member_access = true;
            } else if s.indexable == Indexable::No {
                s.reset_member();
            }
        } else if s.indexable == Indexable::Member {
            s.indexable = if c == '.' && next == Some('.') {
                Indexable::No
            } else if (c == '.' && (!next_space || in_expression))
                || (c == ':' && (next == Some(':') || input.ati(i as isize - 1) == Some(':')))
                || (c == '?' && next == Some('.') && after_next != Some('.'))
                || char_test(&RE_PS_MEMBER_CHAR, c)
            {
                Indexable::Member
            } else {
                Indexable::No
            };
            if s.indexable == Indexable::No {
                s.reset_member();
            }
        }
    }
}

/// Where a nested block opens at this character (the `(`/`{` after a `$`/`@` sigil), if one does.
fn block_opener(s: &Ps<'_>, t: Step) -> Option<usize> {
    let Step {
        i,
        c,
        next,
        in_expression,
        at_boundary,
    } = t;
    if (c == '$' || (at_boundary && c == '@')) && next == Some('(') {
        Some(i + 1)
    } else if at_boundary && c == '@' && next == Some('{') {
        Some(i + 1)
    } else if c == '('
        || c == '{'
        || (c == '['
            && (in_expression
                || s.indexable != Indexable::No
                || (!s.started
                    && !s.invocation
                    && (s.words.is_empty()
                        || s.clause == Some(Clause::Block)
                        || s.clause == Some(Clause::Try)))))
    {
        Some(i)
    } else {
        None
    }
}
