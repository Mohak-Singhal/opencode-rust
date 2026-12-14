//! Bash, Zsh, and POSIX command scanning.

use super::*;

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

fn finish_bash_word(input: &Input, state: &mut BashState, ctx: &mut BashContext) {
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
        state.structure().unwrap().phase = Phase::Do;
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
            if precommand == "exec" && test(&RE_EXEC_A, state.word_at(name).unwrap()) {
                name += 1;
            }
            name += 1;
        }
    }
    name
}

fn finish_bash_command(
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
        own_heredocs(state, &command, newline);
    } else if name < 0
        && !in_header
        && state.command_start.is_some()
        && (state.has_file_redirect || (state.has_redirect && !state.compound_end))
    {
        let command_start = state.command_start.unwrap();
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

fn scan_bash(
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

// Reads the pending heredoc bodies after the newline at index and returns the last index they cover.
fn read_bash_heredocs(
    input: &Input,
    state: &mut BashState,
    index: usize,
    depth: usize,
    ctx: &mut BashContext,
) -> R<isize> {
    let mut end = index;
    let heredocs: Vec<BashHeredoc> = state.heredocs.borrow_mut().drain(..).collect();
    for heredoc in heredocs {
        let Some((source, body_end)) = bash_heredoc(input, end + 1, &heredoc) else {
            return Err(O::Heredoc);
        };
        if let Some(command) = &heredoc.command {
            command.borrow_mut().resource =
                js_trim(input.slice(heredoc.start.unwrap_or(0), body_end)).to_string();
        }
        let mut text = if heredoc.quoted {
            BashText {
                word: source.clone(),
                literal: source.clone(),
                output: String::new(),
            }
        } else {
            BashText::default()
        };
        if !heredoc.quoted {
            let body = Input::new(&source);
            scan_bash_span(
                &body,
                0,
                depth,
                ctx,
                &mut state.commands,
                &SPAN_HEREDOC,
                true,
                Some(&mut text),
            )?;
        }
        if heredoc.binding == Some(true) {
            bash_evaluates_expansion(&text, Evaluation::Deferred, ctx);
        }
        end = body_end;
    }
    Ok(end as isize)
}

// Whether a construct read as one unit holds a newline token that would start pending heredoc bodies.
fn bash_crosses_heredoc(state: &BashState, input: &Input, start: usize, end: usize) -> bool {
    !state.heredocs.borrow().is_empty() && input.slice(start, end).contains('\n')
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

// Word text is unquoted. Quoted text follows double-quote rules. Arithmetic text, including subscripts,
// expands like double-quoted text while its matcher still lets a backslash escape any character.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Word,
    Quoted,
    Arithmetic,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ListMode {
    Array,
    Pattern,
}

struct Span {
    open: Option<char>,
    close: Option<char>,
    reject: &'static str,
    mode: Mode,
}

static SPAN_DOUBLE: Span = Span {
    open: None,
    close: Some('"'),
    reject: "",
    mode: Mode::Quoted,
};
static SPAN_HEREDOC: Span = Span {
    open: None,
    close: None,
    reject: "",
    mode: Mode::Quoted,
};
// Bash rereads `((...))` it cannot parse as arithmetic, such as text with a comment, as nested subshells.
static SPAN_ARITHMETIC: Span = Span {
    open: Some('('),
    close: Some(')'),
    reject: ";#}",
    mode: Mode::Arithmetic,
};
static SPAN_FOR_ARITHMETIC: Span = Span {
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
static SPAN_SUBSCRIPT: Span = Span {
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
static SPAN_ASSIGNMENT_SUBSCRIPT: Span = Span {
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
static SPAN_PARAMETER_QUOTE: Span = Span {
    open: None,
    close: Some('\''),
    reject: "\"}[]",
    mode: Mode::Quoted,
};

fn bash_append(text: &mut BashText, value: &str) {
    text.word.push_str(value);
    text.literal.push_str(value);
}

fn bash_append_char(text: &mut BashText, value: char) {
    text.word.push(value);
    text.literal.push(value);
}

// Scans one quoting or expansion unit at index into commands, appending its text when given a sink.
// Returns the unit's last index, or None when the character is ordinary text.
#[allow(clippy::too_many_arguments)]
fn scan_bash_unit(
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
    if c == '$' && ctx.dialect != Dialect::Bash && (mode == Mode::Word || mode == Mode::Quoted) {
        if let Some(n) = input.sticky(&ZSH_SUBSCRIPT_RE, index) {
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
            return Ok(Some(end));
        }
    }
    let opener: Option<&str> = if c == '$' {
        bash_operator(input, index, &["$$", "$((", "$(", "${", "$[", "$'", "$\""])?
    } else if mode == Mode::Word && (c == '<' || c == '>') {
        bash_operator(input, index, if c == '<' { &["<("] } else { &[">("] })?
    } else {
        None
    };
    if opener == Some("$$") {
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
        if let Some(text) = text.as_deref_mut() {
            text.word.push_str("$$");
        }
        return Ok(Some(index + 1));
    }
    if mode == Mode::Word && opener == Some("$'") {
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
        if let Some(text) = text.as_deref_mut() {
            bash_append(text, &value);
        }
        return Ok(Some(quote_end));
    }
    if mode == Mode::Arithmetic && opener == Some("$'") {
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
        return scan_bash_span(
            input,
            index + 2,
            depth,
            ctx,
            commands,
            &SPAN_ARITHMETIC_QUOTE,
            allow_bracket,
            text,
        )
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
fn bash_evaluates_expansion(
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
fn scan_bash_subscript(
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
fn scan_bash_span(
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
fn scan_bash_nested(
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
fn bash_operator(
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
fn scan_bash_arithmetic(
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

fn scan_bash_parameter(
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

fn scan_bash_conditional(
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

fn scan_bash_array_or_pattern(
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
fn bash_ansi_quote(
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

fn bash_heredoc_delimiter(
    input: &Input,
    start: usize,
    tabs: bool,
    dialect: Dialect,
) -> Option<BashHeredoc> {
    let mut delimiter = String::new();
    let mut dash_delimiter: Option<String> = None;
    let mut quoted = false;
    let mut quote: Option<char> = None;
    let mut end = start;
    let mut started = false;
    let make =
        |delimiter: String, dash_delimiter: Option<String>, quoted: bool, end: usize| BashHeredoc {
            delimiter,
            dash_delimiter,
            quoted,
            tabs,
            binding: None,
            owned: false,
            command: None,
            start: None,
            end,
        };
    let mut index = start;
    while index < input.len() {
        let c = input.chars[index];
        if !started && (c == ' ' || c == '\t') {
            index += 1;
            continue;
        }
        if !started && c == '#' {
            return None;
        }
        if quote.is_none() && " \t\n;&|()<>".contains(c) {
            return if started {
                Some(make(delimiter, dash_delimiter, quoted, end))
            } else {
                None
            };
        }
        if quote.is_none() && c == '$' && input.starts_with("\\\n", index + 1) {
            return None;
        }
        // Dash retains $ in $'...' heredoc delimiters while Bash and Zsh strip $.
        if quote.is_none() && input.starts_with("$'", index) {
            let (value, literal_end) = bash_ansi_quote(input, index + 1, dialect, false).ok()?;
            if Some(literal_end) != input.index_of_char('\'', index + 2) {
                return None;
            }
            let base = dash_delimiter.take().unwrap_or_else(|| delimiter.clone());
            dash_delimiter = Some(format!("{base}${}", input.slice(index + 2, literal_end)));
            delimiter.push_str(&value);
            quoted = true;
            started = true;
            index = literal_end;
            end = index;
            index += 1;
            continue;
        }
        // Bash strips $ from $"..." heredoc delimiters while Zsh and Dash retain $.
        if quote.is_none() && input.starts_with("$\"", index) {
            return None;
        }
        if Some(c) == quote {
            quote = None;
            end = index;
            index += 1;
            continue;
        }
        if c == '\\' && quote != Some('\'') {
            let next = input.at(index + 1)?;
            if next == '\n' {
                index += 2;
                continue;
            }
            // Double quotes only remove escapes for shell-special characters.
            if quote.is_none() || "$`\"\\".contains(next) {
                quoted = true;
                started = true;
                index += 1;
                let escaped = input.chars[index];
                if let Some(dash) = dash_delimiter.as_mut() {
                    dash.push(escaped);
                }
                delimiter.push(escaped);
                end = index;
                index += 1;
                continue;
            }
        }
        if quote.is_none() && (c == '\'' || c == '"') {
            quote = Some(c);
            quoted = true;
            started = true;
            end = index;
            index += 1;
            continue;
        }
        if let Some(dash) = dash_delimiter.as_mut() {
            dash.push(c);
        }
        delimiter.push(c);
        started = true;
        end = index;
        index += 1;
    }
    if started && quote.is_none() {
        Some(make(delimiter, dash_delimiter, quoted, end))
    } else {
        None
    }
}

fn bash_heredoc(input: &Input, start: usize, delimiter: &BashHeredoc) -> Option<(String, usize)> {
    let body_start = start;
    let mut start = start;
    let mut line_start = start;
    let mut line = String::new();
    // Backslashes ending the joined line; an odd count continues it.
    let mut backslashes: usize = 0;
    let len = input.len();
    let max_length = utf16_len(&delimiter.delimiter)
        .max(delimiter.dash_delimiter.as_deref().map_or(0, utf16_len));
    let mut index = start;
    while index <= len {
        if index < len && input.chars[index] != '\n' {
            index += 1;
            continue;
        }
        let raw = input.slice(start, index);
        let text = if delimiter.tabs && start == line_start {
            raw.trim_start_matches('\t')
        } else {
            raw
        };
        let text_chars: Vec<char> = text.chars().collect();
        let mut run = 0;
        while run < text_chars.len() && text_chars[text_chars.len() - 1 - run] == '\\' {
            run += 1;
        }
        backslashes = if run == text_chars.len() {
            backslashes + run
        } else {
            run
        };
        let continued = !delimiter.quoted && backslashes % 2 == 1 && index < len;
        // Joined lines only grow, so text past the delimiter's length cannot change the comparison.
        if utf16_len(&line) <= max_length {
            if continued {
                line.extend(&text_chars[..text_chars.len() - 1]);
            } else {
                line.push_str(text);
            }
        }
        if continued {
            backslashes -= 1;
            start = index + 1;
            index += 1;
            continue;
        }
        if delimiter.dash_delimiter.as_deref() == Some(line.as_str()) {
            return None;
        }
        if line == delimiter.delimiter {
            // Dash does not join backslash-continued delimiter lines; fail closed if a physical delimiter follows.
            if start > line_start && input.includes(&delimiter.delimiter, index + 1) {
                return None;
            }
            return Some((input.slice(body_start, line_start).to_string(), index));
        }
        line.clear();
        backslashes = 0;
        start = index + 1;
        line_start = start;
        index += 1;
    }
    None
}
