//! Header list helpers, `WWW-Authenticate` scope checks and content-type parsing.

use base64::Engine;

use crate::error::McpError;
use crate::oauth::discovery::parse_www_authenticate;

pub(super) type Headers = Vec<(String, String)>;

pub(super) fn header_get<'a>(headers: &'a Headers, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

pub(super) fn header_set(headers: &mut Headers, name: &str, value: &str) {
    headers.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
    headers.push((name.to_string(), value.to_string()));
}

pub(super) fn header_delete(headers: &mut Headers, name: &str) {
    headers.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
}

pub(super) fn merge_accept(headers: &mut Headers, extra: &[&str]) {
    let mut types: Vec<String> = header_get(headers, "accept")
        .map(|a| a.split(',').map(|s| s.trim().to_lowercase()).collect())
        .unwrap_or_default();
    types.extend(extra.iter().map(|s| s.to_string()));
    let mut seen = Vec::new();
    for t in types {
        if !seen.contains(&t) {
            seen.push(t);
        }
    }
    header_set(headers, "accept", &seen.join(", "));
}

/// A 403 `insufficient_scope`: the SDK steps up only with an `OAuthClientProvider`, and a connection's provider is
/// not one, so the SDK throws `InsufficientScopeError` and the server needs a new login.
pub(super) fn insufficient_scope(headers: &reqwest::header::HeaderMap) -> Result<(), McpError> {
    let challenge = parse_www_authenticate(headers);
    if challenge.error.as_deref() != Some("insufficient_scope") {
        return Ok(());
    }
    Err(McpError::InsufficientScope(format!(
        "Insufficient scope{}",
        challenge
            .scope
            .map(|s| format!(": required \"{s}\""))
            .unwrap_or_default()
    )))
}

/// `encodeMcpParamValue`.
pub(super) fn encode_param_value(value: &str) -> String {
    let needs = value.is_empty()
        || (value.starts_with("=?base64?") && value.ends_with("?="))
        || value != value.trim()
        || value
            .chars()
            .any(|c| !(c == '\t' || (' '..='~').contains(&c)));
    if needs {
        format!(
            "=?base64?{}?=",
            base64::engine::general_purpose::STANDARD.encode(value.as_bytes())
        )
    } else {
        value.to_string()
    }
}

/// Media type essence of a `Content-Type` header.
pub(super) fn media_type(header: Option<&str>) -> Option<String> {
    let header = header?;
    let essence = header.split(';').next().unwrap_or("").trim().to_lowercase();
    (!essence.is_empty()).then_some(essence)
}
