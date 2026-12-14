//! Typed input (`makeParser`): decoding parsed flags and arguments into an [`Input`].

use indexmap::IndexMap;
use serde_json::{Map, Value};

use super::ParsedTokens;
use super::error::CliError;
use super::prim::{PVal, parse_prim};
use crate::cli::spec::{ArgDef, ArgMode, Arity, Cmd, FlagDef, Param, Prim};

#[derive(Debug, Clone, PartialEq)]
pub enum V {
    Bool(bool),
    Str(String),
    Int(i64),
    None,
    Some(Box<V>),
    List(Vec<V>),
    Map(IndexMap<String, String>),
}

/// The decoded input of one command, keyed by TS property name in declaration order.
#[derive(Debug, Clone, Default)]
pub struct Input {
    pub values: IndexMap<&'static str, V>,
}

impl Input {
    fn get(&self, key: &str) -> &V {
        self.values.get(key).unwrap_or(&V::None)
    }
    pub fn flag(&self, key: &str) -> bool {
        matches!(self.get(key), V::Bool(true))
    }
    pub fn opt_bool(&self, key: &str) -> Option<bool> {
        match self.get(key) {
            V::Some(v) => match **v {
                V::Bool(b) => Some(b),
                _ => None,
            },
            V::Bool(b) => Some(*b),
            _ => None,
        }
    }
    pub fn str(&self, key: &str) -> Option<String> {
        match self.get(key) {
            V::Str(s) => Some(s.clone()),
            V::Some(v) => match &**v {
                V::Str(s) => Some(s.clone()),
                _ => None,
            },
            _ => None,
        }
    }
    /// A `CliFlag.optionalValue` flag: `None` when absent, `Some(None)` for a bare flag (`true`), `Some(Some(v))`
    /// for `--flag=v`.
    pub fn optional_value(&self, key: &str) -> Option<Option<String>> {
        match self.get(key) {
            V::Some(v) => match &**v {
                V::Str(s) => Some(Some(s.clone())),
                _ => Some(None),
            },
            _ => None,
        }
    }
    pub fn int(&self, key: &str) -> Option<i64> {
        match self.get(key) {
            V::Int(n) => Some(*n),
            V::Some(v) => match **v {
                V::Int(n) => Some(n),
                _ => None,
            },
            _ => None,
        }
    }
    pub fn list(&self, key: &str) -> Vec<String> {
        match self.get(key) {
            V::List(items) => items
                .iter()
                .filter_map(|v| match v {
                    V::Str(s) => Some(s.clone()),
                    _ => None,
                })
                .collect(),
            _ => vec![],
        }
    }
    pub fn map(&self, key: &str) -> Option<IndexMap<String, String>> {
        match self.get(key) {
            V::Some(v) => match &**v {
                V::Map(m) => Some(m.clone()),
                _ => None,
            },
            _ => None,
        }
    }

    /// `JSON.stringify(input)` as the TS handler would see it (Options encoded by Effect).
    pub fn dump(&self) -> String {
        fn conv(v: &V) -> Value {
            match v {
                V::Bool(b) => Value::Bool(*b),
                V::Str(s) => Value::String(s.clone()),
                V::Int(n) => Value::from(*n),
                V::None => serde_json::json!({"_id": "Option", "_tag": "None"}),
                V::Some(v) => {
                    serde_json::json!({"_id": "Option", "_tag": "Some", "value": conv(v)})
                }
                V::List(items) => Value::Array(items.iter().map(conv).collect()),
                V::Map(m) => Value::Object(
                    m.iter()
                        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                        .collect::<Map<_, _>>(),
                ),
            }
        }
        let obj: Map<String, Value> = self
            .values
            .iter()
            .map(|(k, v)| (k.to_string(), conv(v)))
            .collect();
        serde_json::to_string(&Value::Object(obj)).expect("serializing a JSON value cannot fail")
    }
}

fn pval(p: PVal) -> V {
    match p {
        PVal::Bool(b) => V::Bool(b),
        PVal::Str(s) => V::Str(s),
        PVal::Int(n) => V::Int(n),
        PVal::Map(m) => V::Map(m),
    }
}

pub(crate) fn parse_flag(f: &FlagDef, values: &[String]) -> Result<V, CliError> {
    let one = |raw: &str| {
        parse_prim(f.prim, raw)
            .map(pval)
            .map_err(|expected| CliError::InvalidValue {
                option: f.name.into(),
                value: raw.into(),
                expected,
                argument: false,
            })
    };
    if f.prim == Prim::KeyValue {
        if values.is_empty() {
            return Ok(V::None);
        }
        let mut merged = IndexMap::new();
        for raw in values {
            if let V::Map(m) = one(raw)? {
                merged.extend(m);
            }
        }
        return Ok(V::Some(Box::new(V::Map(merged))));
    }
    // effect 4.1.0 `parseFlag`: a single-value flag given more than once fails.
    if matches!(f.arity, Arity::Default(_) | Arity::Optional) && values.len() > 1 {
        return Err(CliError::InvalidValue {
            option: f.name.into(),
            value: format!("{} occurrences", values.len()),
            expected: "at most 1 value".into(),
            argument: false,
        });
    }
    // `CliFlag.optionalValue`: `Flag.map((value) => value || true)`.
    if f.optional_value.is_some() {
        return Ok(match values.first() {
            Some(raw) if raw.is_empty() => V::Some(Box::new(V::Bool(true))),
            Some(raw) => V::Some(Box::new(one(raw)?)),
            None => V::None,
        });
    }
    match f.arity {
        Arity::Default(default) => match values.first() {
            Some(raw) => one(raw),
            None => Ok(match f.prim {
                Prim::Bool => V::Bool(default == "true"),
                Prim::Int(_) => V::Int(default.parse().unwrap_or(0)),
                _ => V::Str(default.into()),
            }),
        },
        Arity::Optional => match values.first() {
            Some(raw) => Ok(V::Some(Box::new(one(raw)?))),
            None => Ok(V::None),
        },
        Arity::Many { .. } => Ok(V::List(
            values
                .iter()
                .map(|r| one(r))
                .collect::<Result<Vec<_>, _>>()?,
        )),
    }
}

pub(crate) fn parse_arg(a: &ArgDef, args: &mut Vec<String>) -> Result<V, CliError> {
    let check = |raw: String| -> Result<V, CliError> {
        parse_prim(a.prim, &raw)
            .map(pval)
            .map_err(|expected| CliError::InvalidValue {
                option: a.name.into(),
                value: raw.clone(),
                expected,
                argument: true,
            })
    };
    match a.mode {
        ArgMode::Required => {
            if args.is_empty() {
                return Err(CliError::MissingArgument {
                    argument: a.name.into(),
                });
            }
            check(args.remove(0))
        }
        ArgMode::Optional => {
            if args.is_empty() {
                return Ok(V::None);
            }
            Ok(V::Some(Box::new(check(args.remove(0))?)))
        }
        ArgMode::Variadic { min, max } => {
            let take = max.map_or(args.len(), |m| m.min(args.len()));
            if take < min {
                return Err(CliError::MissingArgument {
                    argument: a.name.into(),
                });
            }
            let taken: Vec<String> = args.drain(..take).collect();
            Ok(V::List(
                taken
                    .into_iter()
                    .map(check)
                    .collect::<Result<Vec<_>, _>>()?,
            ))
        }
    }
}

/// `commandImpl.parse` for the selected leaf command.
pub fn decode(command: &Cmd, parsed: &ParsedTokens) -> Result<Input, CliError> {
    let mut args = parsed.arguments.clone();
    let mut input = Input::default();
    for p in &command.params {
        let v = match p {
            Param::Flag(f) => {
                let empty = vec![];
                parse_flag(f, parsed.flags.get(f.name).unwrap_or(&empty))?
            }
            Param::Arg(a) => parse_arg(a, &mut args)?,
        };
        input.values.insert(
            match p {
                Param::Flag(f) => f.key,
                Param::Arg(a) => a.key,
            },
            v,
        );
    }
    if !args.is_empty() {
        return Err(CliError::UnexpectedArgument { arguments: args });
    }
    Ok(input)
}

/// Parse a global flag's collected values (`flag.flag.parse(emptyArgs)`).
pub fn decode_global(f: &FlagDef, values: &[String]) -> Result<V, CliError> {
    parse_flag(f, values)
}
