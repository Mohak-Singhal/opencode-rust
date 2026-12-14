//! PowerShell command scanning.

use std::collections::HashSet;
use std::sync::LazyLock;

use fancy_regex::Regex;

use super::{
    Command, Input, MAX_INPUT_LENGTH, MAX_SUBSTITUTION_DEPTH, O, R, ScanOutcome, js, js_space,
    js_trim_end, re, sticky, test, utf16_len,
};

mod lexical;
mod list;
use list::Scan;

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
