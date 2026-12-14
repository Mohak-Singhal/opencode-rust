//! Reserved words, compound-command openers and function heads.

use super::super::command::finish_bash_command;
use super::super::{
    BASH_NON_FUNCTION_KEYWORDS, BashContext, BashState, COPROC_AHEAD_RE, FUNCTION_BODY_RE,
    FUNCTION_HEAD_RE, Kind, Phase, Structure, TIME_AHEAD_RE, at_command_start, bash_in_header,
    bash_statement, end_bash_list, has,
};
use crate::shell::scan::{Dialect, Input, MAX_SUBSTITUTION_DEPTH, O, R};

use super::token_at;

pub(super) fn scan_bash_keyword(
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
            let s = state.structure().ok_or(O::InvalidStructure)?;
            s.phase = Phase::Pattern;
            s.pattern_started = false;
            return Ok(Some(end));
        }
    }
    if let Some((Kind::For, phase @ (Phase::Header | Phase::Do), false, false, _)) = snap {
        if token == Some("in") && (phase == Phase::Do || !state.words.is_empty()) {
            let s = state.structure().ok_or(O::InvalidStructure)?;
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
            state.structure().ok_or(O::InvalidStructure)?.phase = Phase::Do;
        }
    }
    let in_header = bash_in_header(state);
    if let Some(tok) = token {
        if let Some(end) = scan_reserved_word(input, state, ctx, tok, end, in_header)? {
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
    if let Some(end) = open_compound_command(state, ctx, token, depth, end)? {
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

/// Handles `then`/`elif`/`else`/`fi`/`do`/`done`/`esac`; `Ok(None)` means the word is not a reserved word here.
fn scan_reserved_word(
    input: &Input,
    state: &mut BashState,
    ctx: &mut BashContext,
    tok: &str,
    end: isize,
    in_header: bool,
) -> R<Option<isize>> {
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
        let s = state.structure().ok_or(O::InvalidStructure)?;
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
    Ok(None)
}

/// Pushes a new compound-command structure when `token` opens one.
fn open_compound_command(
    state: &mut BashState,
    ctx: &BashContext,
    token: Option<&str>,
    depth: usize,
    end: isize,
) -> R<Option<isize>> {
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
    Ok(None)
}

pub(super) fn bash_function_head_length(input: &Input, start: usize) -> usize {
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
