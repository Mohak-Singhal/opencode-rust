//! Effect CLI (`effect/cli` 4.1.0) compatible lexer and parser: `internal/lexer.ts`,
//! `internal/parser.ts`, `internal/command.ts` (`makeParser`), `Primitive.ts`, `CliError.ts`.
//! The observable behaviour (which tokens bind where, error texts and their order) matches the
//! TypeScript CLI; verified against golden captures of the real framework (`tests/golden`).

use indexmap::IndexMap;

use super::spec::{Cmd, FlagDef, Prim};

mod error;
mod input;
mod prim;

pub use error::CliError;
pub use input::{Input, V, decode, decode_global};
pub(crate) use input::{parse_arg, parse_flag};
use prim::is_bool_literal;
pub use prim::{choice_keys, type_name};
#[cfg(test)]
pub use prim::{infer_server_url, parse_server_url};

// ---------------------------------------------------------------------------------------------
// lexer

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Long {
        name: String,
        raw: String,
        value: Option<String>,
    },
    Short {
        flag: String,
        raw: String,
        value: Option<String>,
    },
    Value(String),
}

impl Tok {
    fn is_flag(&self) -> bool {
        !matches!(self, Tok::Value(_))
    }
    fn flag_name(&self) -> &str {
        match self {
            Tok::Long { name, .. } => name,
            Tok::Short { flag, .. } => flag,
            Tok::Value(v) => v,
        }
    }
    fn raw(&self) -> &str {
        match self {
            Tok::Long { raw, .. } | Tok::Short { raw, .. } => raw,
            Tok::Value(v) => v,
        }
    }
    fn inline(&self) -> Option<&String> {
        match self {
            Tok::Long { value, .. } | Tok::Short { value, .. } => value.as_ref(),
            Tok::Value(_) => None,
        }
    }
}

fn negative_number(arg: &str) -> bool {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^-(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?$").expect("constant regex")
    });
    RE.is_match(arg)
}

/// `lex(argv)` → tokens before the first `--` and the trailing operands after it.
pub fn lex(argv: &[String]) -> (Vec<Tok>, Vec<String>) {
    let (head, trailing) = match argv.iter().position(|a| a == "--") {
        Some(i) => (&argv[..i], argv[i + 1..].to_vec()),
        None => (argv, vec![]),
    };
    let mut tokens = vec![];
    for arg in head {
        if !arg.starts_with('-') || negative_number(arg) {
            tokens.push(Tok::Value(arg.clone()));
        } else if let Some(rest) = arg.strip_prefix("--") {
            match rest.find('=') {
                // `--=x` names no flag: it is a value (4.0.6).
                Some(0) => tokens.push(Tok::Value(arg.clone())),
                Some(eq) => tokens.push(Tok::Long {
                    name: rest[..eq].into(),
                    raw: arg.clone(),
                    value: Some(rest[eq + 1..].into()),
                }),
                None => tokens.push(Tok::Long {
                    name: rest.into(),
                    raw: arg.clone(),
                    value: None,
                }),
            }
        } else if arg.chars().count() > 1 {
            let flags = &arg[1..];
            match flags.find('=') {
                Some(eq) => {
                    // `-abc=v` is `-a -b -c=v` (4.0.6).
                    let mut chars: Vec<char> = flags[..eq].chars().collect();
                    let flag = chars.pop().map(String::from).unwrap_or_default();
                    for ch in chars {
                        tokens.push(Tok::Short {
                            flag: ch.to_string(),
                            raw: format!("-{ch}"),
                            value: None,
                        });
                    }
                    tokens.push(Tok::Short {
                        raw: format!("-{flag}"),
                        flag,
                        value: Some(flags[eq + 1..].into()),
                    })
                }
                None => {
                    for ch in flags.chars() {
                        tokens.push(Tok::Short {
                            flag: ch.to_string(),
                            raw: format!("-{ch}"),
                            value: None,
                        })
                    }
                }
            }
        } else {
            tokens.push(Tok::Value(arg.clone()));
        }
    }
    (tokens, trailing)
}

// ---------------------------------------------------------------------------------------------
// registries

struct Registry<'a> {
    params: Vec<&'a FlagDef>,
}

struct Resolved<'a> {
    param: &'a FlagDef,
    negated: bool,
}

impl<'a> Registry<'a> {
    fn new(params: Vec<&'a FlagDef>) -> Self {
        Registry { params }
    }
    fn index(&self, key: &str) -> Option<&'a FlagDef> {
        self.params
            .iter()
            .copied()
            .find(|p| p.name == key || p.alias == Some(key))
    }
    fn resolve(&self, token: &Tok) -> Option<Resolved<'a>> {
        let name = token.flag_name();
        let direct = self.index(name);
        if let Some(d) = direct
            && d.name == name
        {
            return Some(Resolved {
                param: d,
                negated: false,
            });
        }
        if let Tok::Long { name, .. } = token
            && let Some(canonical) = name.strip_prefix("no-")
            && let Some(p) = self.index(canonical)
            && p.name == canonical
            && p.prim == Prim::Bool
        {
            return Some(Resolved {
                param: p,
                negated: true,
            });
        }
        direct.map(|param| Resolved {
            param,
            negated: false,
        })
    }
}

struct Cursor<'t> {
    tokens: &'t [Tok],
    i: usize,
}

impl<'t> Cursor<'t> {
    fn new(tokens: &'t [Tok]) -> Self {
        Cursor { tokens, i: 0 }
    }
    fn peek(&self) -> Option<&'t Tok> {
        self.tokens.get(self.i)
    }
    fn take(&mut self) -> Option<&'t Tok> {
        let t = self.tokens.get(self.i);
        if t.is_some() {
            self.i += 1;
        }
        t
    }
    fn rest(&self) -> &'t [Tok] {
        &self.tokens[self.i.min(self.tokens.len())..]
    }
}

fn missing_value(spec: &FlagDef) -> CliError {
    let expected = match choice_keys(spec.prim) {
        Some(c) => c.join(" | "),
        None => spec.metavar.unwrap_or(type_name(spec.prim)).to_string(),
    };
    CliError::InvalidValue {
        option: spec.name.into(),
        value: String::new(),
        expected,
        argument: false,
    }
}

/// `consumeFlagValueWithTokens`: the value (or error) plus the tokens it consumed.
fn consume_value(
    cursor: &mut Cursor,
    token: &Tok,
    spec: &FlagDef,
    negated: bool,
) -> (Result<Option<String>, CliError>, Vec<Tok>) {
    if negated {
        let invalid = |v: &str| CliError::InvalidValue {
            option: spec.name.into(),
            value: v.into(),
            expected: format!(
                "omit the value and use {} by itself to set --{} to false",
                token.raw(),
                spec.name
            ),
            argument: false,
        };
        if let Some(v) = token.inline() {
            return (Err(invalid(v)), vec![]);
        }
        if spec.optional_value.is_none()
            && let Some(Tok::Value(v)) = cursor.peek()
            && is_bool_literal(v)
        {
            let t = cursor
                .take()
                .expect("peek() just returned Some for this token")
                .clone();
            return (Err(invalid(v)), vec![t]);
        }
        return (Ok(Some("false".into())), vec![]);
    }
    if let Some(v) = token.inline() {
        return (Ok(Some(v.clone())), vec![]);
    }
    // `Flag.withOptionalValue`: a bare flag takes its optional value, never the next argument.
    if let Some(v) = spec.optional_value {
        return (Ok(Some(v.to_string())), vec![]);
    }
    if spec.prim == Prim::Bool {
        if let Some(Tok::Value(v)) = cursor.peek()
            && is_bool_literal(v)
        {
            let t = cursor
                .take()
                .expect("peek() just returned Some for this token")
                .clone();
            return (Ok(Some(v.clone())), vec![t]);
        }
        return (Ok(Some("true".into())), vec![]);
    }
    if let Some(Tok::Value(v)) = cursor.peek() {
        let t = cursor
            .take()
            .expect("peek() just returned Some for this token")
            .clone();
        return (Ok(Some(v.clone())), vec![t]);
    }
    (Err(missing_value(spec)), vec![])
}

pub type FlagMap = IndexMap<String, Vec<String>>;

fn empty_map(params: &[&FlagDef]) -> FlagMap {
    params
        .iter()
        .map(|p| (p.name.to_string(), vec![]))
        .collect()
}

// ---------------------------------------------------------------------------------------------
// global flags (`consumeGlobalFlags`)

pub struct GlobalScan {
    pub flags: FlagMap,
    pub remainder: Vec<Tok>,
    pub errors: Vec<CliError>,
}

pub fn consume_global_flags(tokens: &[Tok], command: &Cmd, globals: &[FlagDef]) -> GlobalScan {
    let registry = Registry::new(globals.iter().collect());
    let mut out = GlobalScan {
        flags: empty_map(&registry.params),
        remainder: vec![],
        errors: vec![],
    };
    fn level(tokens: &[Tok], command: &Cmd, registry: &Registry, out: &mut GlobalScan) -> Vec<Tok> {
        let local = Registry::new(command.flags().collect());
        let mut cursor = Cursor::new(tokens);
        let mut remainder = vec![];
        let mut awaiting_first = true;
        while let Some(token) = cursor.take() {
            if token.is_flag() {
                let l = local.resolve(token);
                let g = registry.resolve(token);
                if let Some(l) = &l
                    && (g.is_none()
                        || !awaiting_first
                        || !local_precedes_subcommand(
                            token,
                            cursor.rest(),
                            l,
                            command,
                            &local,
                            registry,
                        ))
                {
                    remainder.push(token.clone());
                    let (_, consumed) = consume_value(&mut cursor, token, l.param, l.negated);
                    remainder.extend(consumed);
                    continue;
                }
                if let Some(g) = g {
                    let (value, _) = consume_value(&mut cursor, token, g.param, g.negated);
                    match value {
                        Err(e) => out.errors.push(e),
                        Ok(Some(v)) => out
                            .flags
                            .get_mut(g.param.name)
                            .expect("flags pre-populated for every param by empty_map")
                            .push(v),
                        Ok(None) => {}
                    }
                    continue;
                }
                remainder.push(token.clone());
                continue;
            }
            if let Tok::Value(v) = token
                && awaiting_first
            {
                if let Some(sub) = command.find(v) {
                    remainder.push(token.clone());
                    remainder.extend(level(cursor.rest(), sub, registry, out));
                    return remainder;
                }
                awaiting_first = false;
            }
            remainder.push(token.clone());
        }
        remainder
    }
    let rem = level(tokens, command, &registry, &mut out);
    out.remainder = rem;
    out
}

fn local_precedes_subcommand(
    token: &Tok,
    rest: &[Tok],
    resolved: &Resolved,
    command: &Cmd,
    local: &Registry,
    globals: &Registry,
) -> bool {
    let mut cursor = Cursor::new(rest);
    let _ = consume_value(&mut cursor, token, resolved.param, resolved.negated);
    while let Some(t) = cursor.take() {
        if t.is_flag() {
            if let Some(k) = local.resolve(t).or_else(|| globals.resolve(t)) {
                let _ = consume_value(&mut cursor, t, k.param, k.negated);
            }
            continue;
        }
        if let Tok::Value(v) = t {
            return command.find(v).is_some();
        }
    }
    false
}

// ---------------------------------------------------------------------------------------------
// command levels (`parseArgs`)

#[derive(Debug, Clone, Default)]
pub struct ParsedTokens {
    pub flags: FlagMap,
    pub arguments: Vec<String>,
    pub subcommand: Option<(String, Box<ParsedTokens>)>,
    pub errors: Vec<CliError>,
}

impl ParsedTokens {
    pub fn command_path(&self) -> Vec<String> {
        match &self.subcommand {
            None => vec![],
            Some((name, sub)) => {
                let mut p = vec![name.clone()];
                p.extend(sub.command_path());
                p
            }
        }
    }
    pub fn all_errors(&self) -> Vec<CliError> {
        self.errors.clone()
    }
    /// The leaf level's parsed tokens.
    pub fn leaf(&self) -> &ParsedTokens {
        match &self.subcommand {
            Some((_, sub)) => sub.leaf(),
            None => self,
        }
    }
}

fn suggest(input: &str, candidates: &[String]) -> Vec<String> {
    fn lev(a: &[u16], b: &[u16]) -> usize {
        let (m, n) = (a.len(), b.len());
        let mut dp = vec![vec![0usize; n + 1]; m + 1];
        for (i, row) in dp.iter_mut().enumerate() {
            row[0] = i;
        }
        for (j, cell) in dp[0].iter_mut().enumerate() {
            *cell = j;
        }
        for i in 1..=m {
            for j in 1..=n {
                let cost = usize::from(a[i - 1] != b[j - 1]);
                dp[i][j] = (dp[i - 1][j] + 1)
                    .min(dp[i][j - 1] + 1)
                    .min(dp[i - 1][j - 1] + cost);
            }
        }
        dp[m][n]
    }
    let a: Vec<u16> = input.encode_utf16().collect();
    let mut d: Vec<(usize, &String)> = candidates
        .iter()
        .map(|c| (lev(&a, &c.encode_utf16().collect::<Vec<_>>()), c))
        .filter(|(d, _)| *d <= 2)
        .collect();
    d.sort_by_key(|(d, _)| *d);
    let Some(min) = d.first().map(|x| x.0) else {
        return vec![];
    };
    d.into_iter()
        .filter(|(x, _)| *x == min)
        .map(|(_, c)| c.clone())
        .collect()
}

fn unrecognized(token: &Tok, params: &[&FlagDef], path: &[String]) -> CliError {
    let printable = match token {
        Tok::Long { name, .. } => format!("--{name}"),
        Tok::Short { flag, .. } => format!("-{flag}"),
        Tok::Value(v) => v.clone(),
    };
    let mut valid = vec![];
    for p in params {
        if p.hidden {
            continue;
        }
        valid.push(p.name.to_string());
        if p.prim == Prim::Bool {
            valid.push(format!("no-{}", p.name));
        }
        if let Some(a) = p.alias {
            valid.push(a.to_string());
        }
    }
    let suggestions = suggest(token.flag_name(), &valid)
        .into_iter()
        .map(|n| {
            if n.chars().count() == 1 {
                format!("-{n}")
            } else {
                format!("--{n}")
            }
        })
        .collect();
    CliError::UnrecognizedOption {
        option: printable,
        command: path.to_vec(),
        suggestions,
    }
}

pub fn parse_args(
    tokens: &[Tok],
    trailing: &[String],
    command: &Cmd,
    parent_path: &[String],
) -> ParsedTokens {
    let mut path = parent_path.to_vec();
    path.push(command.name.to_string());
    let registry = Registry::new(command.flags().collect());
    let mut flags = empty_map(&registry.params);
    let mut arguments: Vec<String> = vec![];
    let mut errors: Vec<CliError> = vec![];
    let mut awaiting_first = true;
    let mut cursor = Cursor::new(tokens);
    while let Some(token) = cursor.take() {
        if token.is_flag() {
            match registry.resolve(token) {
                None => errors.push(unrecognized(token, &registry.params, &path)),
                Some(r) => match consume_value(&mut cursor, token, r.param, r.negated).0 {
                    Err(e) => errors.push(e),
                    Ok(Some(v)) => flags
                        .get_mut(r.param.name)
                        .expect("flags pre-populated for every param by empty_map")
                        .push(v),
                    Ok(None) => {}
                },
            }
            continue;
        }
        let Tok::Value(value) = token else { continue };
        if awaiting_first {
            if let Some(sub) = command.find(value) {
                let mut selected = path.clone();
                selected.push(sub.name.to_string());
                // Local flags are not inherited by subcommands.
                for p in &registry.params {
                    if flags.get(p.name).is_some_and(|v| !v.is_empty()) {
                        errors.push(CliError::UnrecognizedOption {
                            option: format!("--{}", p.name),
                            command: selected.clone(),
                            suggestions: vec![],
                        });
                    }
                }
                let child = parse_args(cursor.rest(), trailing, sub, &path);
                let mut all = errors;
                all.extend(child.errors.iter().cloned());
                return ParsedTokens {
                    flags,
                    arguments: vec![],
                    subcommand: Some((sub.name.to_string(), Box::new(child))),
                    errors: all,
                };
            }
            let expects_args = command.args().next().is_some();
            if !expects_args && !command.subcommands.is_empty() {
                let mut keys = vec![];
                // Unlisted subcommands are left out so a typo cannot reveal them.
                for s in command.listed() {
                    keys.push(s.name.to_string());
                    if let Some(a) = s.alias {
                        keys.push(a.to_string());
                    }
                }
                errors.push(CliError::UnknownSubcommand {
                    subcommand: value.clone(),
                    parent: path.clone(),
                    suggestions: suggest(value, &keys),
                });
            }
            awaiting_first = false;
        }
        arguments.push(value.clone());
    }
    arguments.extend(trailing.iter().cloned());
    ParsedTokens {
        flags,
        arguments,
        subcommand: None,
        errors,
    }
}

#[cfg(test)]
mod tests;
