//! Primitive value parsing (`Primitive.ts`): booleans, numbers, choices and server URLs.

use indexmap::IndexMap;

use crate::cli::spec::{IntCheck, Prim};

pub const TRUE_LITERALS: &[&str] = &["true", "yes", "on", "1", "y"];
pub const FALSE_LITERALS: &[&str] = &["false", "no", "off", "0", "n"];

pub(super) fn is_bool_literal(v: &str) -> bool {
    TRUE_LITERALS.contains(&v) || FALSE_LITERALS.contains(&v)
}

pub fn type_name(prim: Prim) -> &'static str {
    match prim {
        Prim::Bool => "boolean",
        Prim::Str | Prim::NonEmpty | Prim::ServerUrl | Prim::InferServerUrl => "string",
        Prim::Int(_) => "integer",
        Prim::Choice(_) => "choice",
        Prim::KeyValue => "key=value",
    }
}

pub fn choice_keys(prim: Prim) -> Option<&'static [&'static str]> {
    match prim {
        Prim::Choice(c) => Some(c),
        _ => None,
    }
}

/// Parsed value of one primitive.
#[derive(Debug, Clone, PartialEq)]
pub enum PVal {
    Bool(bool),
    Str(String),
    Int(i64),
    Map(IndexMap<String, String>),
}

fn finite_number(v: &str) -> bool {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^[+-]?\d*\.?\d+(?:[Ee][+-]?\d+)?$").expect("constant regex")
    });
    RE.is_match(v)
}

/// Parse one raw value; `Err(expected)` carries the primitive's failure message.
pub fn parse_prim(prim: Prim, value: &str) -> Result<PVal, String> {
    match prim {
        Prim::Bool => {
            if TRUE_LITERALS.contains(&value) {
                Ok(PVal::Bool(true))
            } else if FALSE_LITERALS.contains(&value) {
                Ok(PVal::Bool(false))
            } else {
                Err(r#"Expected "true" | "yes" | "on" | "1" | "y" | "false" | "no" | "off" | "0" | "n""#.into())
            }
        }
        Prim::Str => Ok(PVal::Str(value.into())),
        Prim::NonEmpty => {
            if value.is_empty() {
                Err("Schema validation failed: Expected a value with a length of at least 1".into())
            } else {
                Ok(PVal::Str(value.into()))
            }
        }
        Prim::Int(check) => {
            if !finite_number(value) {
                return Err("Expected a string representing a finite number".into());
            }
            let n: f64 = value.parse().map_err(|_| "Expected a string representing a finite number".to_string())?;
            if !n.is_finite() || n.fract() != 0.0 || n.abs() > 9_007_199_254_740_991.0 {
                return Err("Expected an integer".into());
            }
            let n = n as i64;
            match check {
                IntCheck::None => {}
                IntCheck::Min(min) if n < min => {
                    return Err(format!("Schema validation failed: Expected a value greater than or equal to {min}"));
                }
                IntCheck::Between(a, b) if n < a || n > b => {
                    return Err(format!("Schema validation failed: Expected a value between {a} and {b}"));
                }
                _ => {}
            }
            Ok(PVal::Int(n))
        }
        Prim::Choice(choices) => {
            if choices.contains(&value) {
                Ok(PVal::Str(value.into()))
            } else {
                Err(choices.iter().map(|c| format!("\"{c}\"")).collect::<Vec<_>>().join(" | "))
            }
        }
        Prim::KeyValue => {
            let Some(sep) = value.find('=') else {
                return Err(format!("Invalid key=value format. Expected format: key=value, got: {value}"));
            };
            let (k, v) = (&value[..sep], &value[sep + 1..]);
            if k.is_empty() || v.is_empty() {
                return Err(format!("Invalid key=value format. Both key and value must be non-empty. Got: {value}"));
            }
            let mut m = IndexMap::new();
            m.insert(k.to_string(), v.to_string());
            Ok(PVal::Map(m))
        }
        Prim::ServerUrl => parse_server_url(value)
            .map(PVal::Str)
            .map_err(|_| "Expected an HTTP(S) server URL without credentials, query parameters, or a fragment".to_string()),
        Prim::InferServerUrl => infer_server_url(value)
            .map(PVal::Str)
            .map_err(|_| "Expected an http(s) server URL or a host such as example.com".to_string()),
    }
}

/// `inferServerURL` (v2.4.6 `services/service-urls.ts:11-22`): a value with `://` must be an http(s) URL and is kept
/// as given; a bare host gets `https://`, except loopback hosts, which get `http://` (local servers rarely have TLS,
/// and guessing `http://` for a remote host would send `OPENCODE_PASSWORD` in cleartext).
pub fn infer_server_url(value: &str) -> Result<String, &'static str> {
    const INVALID: &str = "Invalid server URL";
    if value.contains("://") {
        let url = url::Url::parse(value).map_err(|_| INVALID)?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(INVALID);
        }
        return Ok(value.to_string());
    }
    let url = url::Url::parse(&format!("http://{value}")).map_err(|_| INVALID)?;
    let hostname = match url.host() {
        Some(url::Host::Ipv6(ip)) => format!("[{ip}]"),
        Some(host) => host.to_string(),
        None => String::new(),
    };
    let scheme = if is_loopback_host(&hostname) {
        "http"
    } else {
        "https"
    };
    Ok(format!("{scheme}://{value}"))
}

/// `isLoopback(hostname)` (v2.4.6 `services/service-urls.ts:32-37`) on a WHATWG hostname.
fn is_loopback_host(hostname: &str) -> bool {
    let normalized = hostname.strip_suffix('.').unwrap_or(hostname);
    if normalized == "localhost"
        || normalized.ends_with(".localhost")
        || normalized == "::1"
        || normalized == "[::1]"
    {
        return true;
    }
    normalized.parse::<std::net::Ipv4Addr>().is_ok() && normalized.starts_with("127.")
}

/// `parseServerURL` (`services/service-urls.ts`): an HTTP(S) URL without credentials, query or fragment, with its
/// trailing slashes removed.
pub fn parse_server_url(value: &str) -> Result<String, &'static str> {
    const INVALID: &str = "Invalid server URL";
    let url = url::Url::parse(value).map_err(|_| INVALID)?;
    let bad = !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some_and(|q| !q.is_empty())
        || url.fragment().is_some_and(|f| !f.is_empty());
    if bad {
        return Err(INVALID);
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}
