//! Bash, Zsh, and POSIX command scanning.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::LazyLock;

use fancy_regex::Regex;

use super::{
    CmdRef, Command, Dialect, Input, MAX_INPUT_LENGTH, MAX_SUBSTITUTION_DEPTH, O, OpaqueReason, R,
    ScanOutcome, js, re, sticky, utf16_len,
};

mod command;
mod expansion;
mod heredoc;
mod list;
mod unit;
use command::finish_bash_command;
use list::scan_bash;

// ---------------------------------------------------------------------------------------------
// Bash constants

const BASH_REDIRECTS: &[&str] = &[
    "&>>", "&>", "<<<", "<<-", "<<", "<>", "<&", ">&", ">|", ">>", ">", "<",
];
const BASH_LIST_OPERATORS: &[&str] = &["&&", "||", "|&"];
const ZSH_LIST_OPERATORS: &[&str] = &["&&", "||", "|&", "&!", "&|"];
const BASH_CASE_OPERATORS: &[&str] = &[";;&", ";;", ";&", ";|", "&&", "||", "|&"];
const ZSH_CASE_OPERATORS: &[&str] = &[";;&", ";;", ";&", ";|", "&&", "||", "|&", "&!", "&|"];
const BASH_BINDING_BUILTINS: &[&str] = &[
    "declare",
    "typeset",
    "local",
    "export",
    "readonly",
    "private",
    "unset",
    "read",
    "getln",
    "vared",
    "getopts",
    "mapfile",
    "readarray",
    "compgen",
    "zparseopts",
    "zregexparse",
    "zformat",
    "zstyle",
    "zstat",
    "stat",
];
const BASH_ARITHMETIC_COMPARISONS: &[&str] = &["-eq", "-ne", "-lt", "-le", "-gt", "-ge"];
const BASH_ASSIGNMENT_DECLARATIONS: &[&str] =
    &["declare", "typeset", "export", "readonly", "local"];
const BASH_DECLARATIONS: &[&str] = &[
    "declare", "typeset", "export", "readonly", "local", "unset", "unsetenv",
];
const BASH_PRECOMMANDS: &[&str] = &["builtin", "command", "time", "coproc", "!"];
const ZSH_PRECOMMANDS: &[&str] = &["noglob", "nocorrect", "exec", "-"];
const ZSH_ARITHMETIC_BUILTINS: &[&str] = &[
    "integer", "float", "exit", "return", "shift", "break", "continue", "bye", "logout",
];
const BASH_NON_FUNCTION_KEYWORDS: &[&str] = &[
    "if", "for", "select", "case", "then", "elif", "else", "fi", "do", "done", "in", "esac",
];
const BASH_UNIT_STARTS: &str = "\\$'\"`<>";

fn has(set: &[&str], value: &str) -> bool {
    set.contains(&value)
}

regex!(
    BASH_EXPANSION_RE,
    r"\$(?:\\[^\n\r\x{2028}\x{2029}]|\\\n)*[({]|`"
);
regex!(
    BASH_ESCAPE_RE,
    r"\\(?:x[\da-fA-F]{1,2}|[0-7]{1,3}|u[\da-fA-F]{1,4}|U[\da-fA-F]{1,8})"
);
regex!(TOKEN_RE, sticky r"[A-Za-z_][A-Za-z0-9_]*(?=(?:\\\n)*(?:[ \t\n;|&()<>]|$))");
regex!(BRACE_CLOSE_AHEAD_RE, sticky r"(?:\\\n)*(?:[ \t\n;&|()<>]|$)");
regex!(SPACE_CONTINUATION_AHEAD_RE, sticky r"(?:\\\n)*[ \t\n]");
regex!(NEGATION_AHEAD_RE, sticky r"(?:\\\n)*[ \t\n(]");
regex!(
    COPROC_AHEAD_RE,
    sticky r"coproc(?:[ \t]|\\\n)+(?:--(?:[ \t]|\\\n)+)?(?:[A-Za-z_][A-Za-z0-9_]*(?:[ \t]|\\\n)+)?(?=(?:!(?:[ \t]|\\\n)*)*(?:[{(]|\[\[(?:\\\n)*[ \t\n]|(?:if|while|until|for|select|case|repeat)(?![A-Za-z0-9_])))"
);
regex!(
    TIME_AHEAD_RE,
    sticky r"time(?:[ \t]|\\\n)+(?:-p(?:[ \t]|\\\n)+)?(?:--(?:[ \t]|\\\n)+)?(?=(?:!(?:[ \t]|\\\n)*)*(?:[{(]|\[\[(?:\\\n)*[ \t\n]|(?:if|while|until|for|select|case|repeat)(?![A-Za-z0-9_])))"
);
regex!(
    FUNCTION_HEAD_RE,
    sticky r"(function[ \t](?:[ \t]|\\\n)*)?([A-Za-z_][\w.:+@%-]*)?(?:[ \t]|\\\n)*(\([ \t]*\))?((?:[ \t\n]|\\\n|#[^\n]*\n)*)"
);
regex!(
    FUNCTION_BODY_RE,
    sticky r"[{(]|\[\[(?=(?:\\\n)*[ \t\n])|(?:if|while|until|for|select|case|repeat)(?=(?:\\\n)*(?:[ \t\n(]|$))"
);
regex!(
    DO_AHEAD_RE,
    sticky r"(?:[ \t\n;]|\\\n|#[^\n]*(?:\n|$))*(?:do(?=(?:\\\n)*(?:[ \t\n;{(]|$))|\{(?=(?:\\\n)*[ \t\n]))"
);
regex!(NOFORK_OPEN_RE, sticky r"\$\{(?:\\\n)*(?:[ \t\n]|\|)");
regex!(
    ZSH_SAFE_FLAGS_RE,
    sticky r"\$\{\((?:[@AaBbCcDEfFikLMmNnOopPqStUuVvWwXZz0-]|q[+]|[js]([^({\[<\\])(?:(?!\1)[^)])*\1)*\)"
);
regex!(ZSH_QUOTED_FLAG_ARG_RE, r"[js]([^({\[<\\])(?:(?!\1)[^)])*\1");
regex!(ZSH_GLOB_MODIFIER_RE, sticky r"(?:[\^=~#+]|\\\n)*~");
// Trailing Zsh glob qualifiers without code execution (e, +cmd), delimiters (f, u, g, P), modifiers (:), or math expressions.
regex!(
    ZSH_GLOB_QUALIFIER_RE,
    sticky r"\((?:[/F.@=*rwxAIERWsStUG^MTNDn-]|[oO][nLlamcdN]|[amc][Mwhmsd]?[-+]?\d+|L[kKmMpPgGtT]?[-+]?\d+|[lY][-+]?\d+|\[[-+]?\d+(?:,[-+]?\d+)?\]|,)+\)(?=(?:\\\n)*(?:[ \t\n;&|<>)]|$))"
);
regex!(ZSH_SUBSCRIPT_RE, sticky r"\$(?:[\^=+~#]|\\\n)*(?:[A-Za-z_](?:[A-Za-z0-9_]|\\\n)*|[@*#?$!0-9-])(?:\\\n)*\[");
regex!(LINE_CONTINUATION_RE, sticky r"(?:\\\n)*");
regex!(PARAMETER_PREFIX_RE, sticky r"(?:\\\n)*(?:\([^)]*\))?(?:[!#^=+~]|\\\n)*");
regex!(PARAMETER_NAME_RE, sticky r"(?:[A-Za-z_](?:[A-Za-z0-9_]|\\\n)*|\d(?:\d|\\\n)*|[@*#?$!-])(?:\\\n)*");
regex!(PARAMETER_PROMPT_RE, sticky r"@(?:\\\n)*[EP](?:\\\n)*\}");

// Word tests (non-sticky)
regex!(
    RE_ZSH_SINK_WORD,
    r"^(?:-[A-Za-z]*v)?(?:(?:dis_)?(?:functions|[gs]?aliases)|options|commands)(?:\+?=|\[|$)"
);
regex!(RE_SET_A, r"^[-+][A-Za-z0-9]*A");
regex!(RE_EFIN, r"[EFin]");
regex!(RE_DECL_ARRAY_VALUE, r"\+?=(?:\(|[$`])");
regex!(RE_PRINT_V, r"^-[A-Za-z]*v");
regex!(RE_PRINTF_V, r"^-v");
regex!(RE_WAIT_P, r"^-[nf]*p");
regex!(RE_WAIT_P_END, r"^-[nf]*p$");
regex!(RE_EXEC_A, r"^-[cl]*a$");
regex!(RE_SET_K, r"^-[A-Za-z0-9]*k");
regex!(RE_SET_O, r"^[-+][A-Za-z0-9]*o");
regex!(RE_SETOPT_M, r"^-[A-Za-z0-9]*m");
regex!(RE_SETOPT_STRIP, r"(?i)^[-+][A-Za-z0-9]*?o");
regex!(
    RE_SETOPT_NAMES,
    r"^(?:no)?(?:globsubst|kshglob|promptsubst|promptvars|aliases)$"
);
regex!(RE_CF, r"[CF]");
regex!(RE_NAME, r"^[A-Za-z_][A-Za-z0-9_]*$");
regex!(RE_NAME_PLUS, r"^[A-Za-z_][A-Za-z0-9_]*\+?$");
regex!(RE_DOLLAR_BACKTICK, r"[$`]");
regex!(RE_PATTERN_TAIL, r"[?*+@!]$");
regex!(RE_FD_PREFIX, r"^(?:\d+|\{[A-Za-z_][A-Za-z0-9_]*\})$");
regex!(RE_ARITH_SINK, r"[A-Za-z_]|(?:\$(?![?#!-]|\$(?!\[)))");
regex!(RE_OPEN_CHARS, r"[({`]");
regex!(RE_DOLLAR_QUOTE_POSIX, r#"[#"\n]|\\'"#);
regex!(RE_ARITH_QUOTE_REJECT, r#"[()\[\];"}]"#);
regex!(RE_NULLCMD, r"^(?:READ)?NULLCMD$");
regex!(
    RE_ZSH_SINK_NAME,
    r"^(?:(?:dis_)?(?:functions|[gs]?aliases)|options|commands)$"
);
regex!(RE_BANG_PARAM, r"^(?:\\\n)*!");

// ---------------------------------------------------------------------------------------------
// Bash scanner state

/// Shared across one scan: the work budget, the shell dialect, and whether a bound expansion reaches a variable sink.
struct BashContext {
    remaining: i64,
    dialect: Dialect,
    bound_dollar: bool,
    bound_open: bool,
    bound_bracket: bool,
    sink_bracket: bool,
    variable_sink: bool,
    eval_sink: bool,
}

#[derive(Clone)]
struct BashHeredoc {
    delimiter: String,
    dash_delimiter: Option<String>,
    quoted: bool,
    tabs: bool,
    binding: Option<bool>,
    owned: bool,
    command: Option<CmdRef>,
    start: Option<usize>,
    end: usize,
}

type Heredocs = Rc<RefCell<Vec<BashHeredoc>>>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    If,
    While,
    Until,
    For,
    Case,
    Repeat,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Header,
    Condition,
    Pattern,
    Body,
    Do,
}

struct Structure {
    kind: Kind,
    phase: Phase,
    count: usize,
    saw_else: bool,
    saw_in: bool,
    pattern_started: bool,
    parenthesized: bool,
}

/// A word's cooked text, the literal text it decodes to apart from its expansions, and the literal text of its
/// command substitutions' words, which stands in for their output.
#[derive(Default, Clone)]
struct BashText {
    word: String,
    literal: String,
    output: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Evaluation {
    Arithmetic,
    Binding,
    Deferred,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Close {
    Paren,
    Brace,
    Nofork,
}

struct BashState<'o> {
    commands: Vec<CmdRef>,
    nested_commands: Vec<CmdRef>,
    words: Vec<String>,
    raw_words: Vec<String>,
    heredocs: Heredocs,
    structures: Vec<Structure>,
    text: BashText,
    word_started: bool,
    word_start: usize,
    word_end: usize,
    command_start: Option<usize>,
    redirect_word_count: Option<usize>,
    redirect_prefix_end: Option<usize>,
    ampersand_redirect_words: Option<usize>,
    command_word_index: isize,
    assignment_word: bool,
    assignment_head_unsafe: bool,
    invalid: Option<OpaqueReason>,
    redirect_target: bool,
    dup_redirect: bool,
    here_string: bool,
    has_redirect: bool,
    has_file_redirect: bool,
    compound_end: bool,
    dangling: bool,
    outer: Option<&'o mut BashText>,
}

impl BashState<'_> {
    fn structure(&mut self) -> Option<&mut Structure> {
        self.structures.last_mut()
    }
    fn structure_ref(&self) -> Option<&Structure> {
        self.structures.last()
    }
    fn word_at(&self, i: isize) -> Option<&str> {
        if i < 0 {
            None
        } else {
            self.words.get(i as usize).map(String::as_str)
        }
    }
    fn set_invalid(&mut self, reason: OpaqueReason) {
        if self.invalid.is_none() {
            self.invalid = Some(reason);
        }
    }
}

pub fn scan(input: &str, dialect: Dialect) -> ScanOutcome {
    if utf16_len(input) > MAX_INPUT_LENGTH {
        return ScanOutcome::Opaque(O::InvalidStructure);
    }
    let input = Input::new(input);
    let mut context = BashContext {
        remaining: (MAX_INPUT_LENGTH * MAX_SUBSTITUTION_DEPTH) as i64,
        dialect,
        bound_dollar: false,
        bound_open: false,
        bound_bracket: false,
        sink_bracket: false,
        variable_sink: false,
        eval_sink: false,
    };
    match scan_bash(&input, 0, 0, &mut context, None, None, None) {
        Err(reason) => ScanOutcome::Opaque(reason),
        Ok(_)
            if context.bound_dollar
                && context.bound_open
                && (context.eval_sink
                    || ((context.bound_bracket || context.sink_bracket)
                        && context.variable_sink)) =>
        {
            ScanOutcome::Opaque(O::DynamicExecution)
        }
        Ok((commands, _)) => ScanOutcome::Scanned(unwrap_commands(commands)),
    }
}

fn unwrap_commands(commands: Vec<CmdRef>) -> Vec<Command> {
    commands.into_iter().map(|c| c.borrow().clone()).collect()
}

fn bash_statement(state: &mut BashState) {
    if let Some(structure) = state.structure() {
        structure.count += 1;
    }
}

fn bash_in_header(state: &BashState) -> bool {
    matches!(
        state.structure_ref().map(|s| s.phase),
        Some(Phase::Header | Phase::Pattern | Phase::Do)
    )
}

fn at_command_start(state: &BashState) -> bool {
    state.words.is_empty() && !state.has_redirect && !state.compound_end && !bash_in_header(state)
}

fn pending(state: &BashState) -> bool {
    state.word_started || !state.words.is_empty() || state.has_redirect || state.compound_end
}

/// Ends the current list; false when an operator still awaits its command.
fn end_bash_list(input: &Input, state: &mut BashState, ctx: &mut BashContext) -> bool {
    if pending(state) {
        finish_bash_command(input, state, ctx, false, true);
    }
    !state.dangling
}

fn close_bash_list(
    input: &Input,
    mut state: BashState,
    ctx: &mut BashContext,
    end: usize,
) -> R<(Vec<CmdRef>, usize)> {
    if !end_bash_list(input, &mut state, ctx) {
        return Err(O::InvalidStructure);
    }
    if let Some(invalid) = state.invalid {
        return Err(invalid);
    }
    if !state.structures.is_empty() {
        return Err(O::CompoundCommand);
    }
    Ok((state.commands, end))
}

fn new_state<'o>(
    start: usize,
    heredocs: Option<Heredocs>,
    outer: Option<&'o mut BashText>,
) -> BashState<'o> {
    BashState {
        commands: vec![],
        nested_commands: vec![],
        words: vec![],
        raw_words: vec![],
        heredocs: heredocs.unwrap_or_default(),
        structures: vec![],
        text: BashText::default(),
        word_started: false,
        word_start: start,
        word_end: start,
        command_start: None,
        redirect_word_count: None,
        redirect_prefix_end: None,
        ampersand_redirect_words: None,
        command_word_index: -1,
        assignment_word: false,
        assignment_head_unsafe: false,
        invalid: None,
        redirect_target: false,
        dup_redirect: false,
        here_string: false,
        has_redirect: false,
        has_file_redirect: false,
        compound_end: false,
        dangling: false,
        outer,
    }
}
