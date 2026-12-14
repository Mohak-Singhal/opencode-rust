//! Overlay merging and settings extraction for provider and model settings.

use super::HeaderMap;
use crate::json::Object;
use crate::types::{
    DEFAULT_CHUNK_TIMEOUT_MS as HTTP_CHUNK_TIMEOUT_MS, DEFAULT_HTTP_TIMEOUT_MS, HttpOptions,
    HttpTimeout, RequestEncoding,
};
use indexmap::IndexMap;
use serde_json::Value;

// ---------------------------------------------------------------------------------------------
// Overlays
// ---------------------------------------------------------------------------------------------

/// `Provider.mergeOverlay`: keys of `base` then new keys of `overlay`; nested records merge, everything
/// else is replaced by the overlay value.
pub fn merge_overlay(base: Option<&Object>, overlay: Option<&Object>) -> Option<Object> {
    match (base, overlay) {
        (None, None) => None,
        (None, Some(o)) => Some(o.clone()),
        (Some(b), None) => Some(b.clone()),
        (Some(b), Some(o)) => Some(merge_objects(b, o)),
    }
}

fn merge_objects(base: &Object, overlay: &Object) -> Object {
    let mut out = base.clone();
    for (key, right) in overlay {
        let merged = match (out.get(key), right) {
            (Some(Value::Object(left)), Value::Object(right)) => {
                Value::Object(merge_objects(left, right))
            }
            _ => right.clone(),
        };
        out.insert(key.clone(), merged);
    }
    out
}

/// `Provider.mergeHeaders`: case-insensitive merge; a header keeps its first position and takes the
/// later spelling and value.
pub fn merge_headers(base: Option<&HeaderMap>, overlay: Option<&HeaderMap>) -> Option<HeaderMap> {
    match (base, overlay) {
        (None, None) => None,
        (None, Some(o)) => Some(o.clone()),
        (Some(b), None) => Some(b.clone()),
        (Some(b), Some(o)) => {
            let mut by_lower: IndexMap<String, (String, String)> = IndexMap::new();
            for (k, v) in b.iter().chain(o.iter()) {
                by_lower.insert(k.to_lowercase(), (k.clone(), v.clone()));
            }
            Some(by_lower.into_values().collect())
        }
    }
}

/// The `Provider.Settings` fields OpenCode reads itself; every other key is a provider option for the package.
/// `tls` (the client certificate, 2.3.0) is one of them, so it is never sent as a provider option.
pub const SETTINGS_KEYS: &[&str] = &[
    "timeout",
    "headerTimeout",
    "chunkTimeout",
    "compaction",
    "cache",
    "transport",
    "encoding",
    "tls",
];
/// Provider-only settings that models do not inherit (the `Provider.Settings` fields `Model.Settings` lacks).
pub const PROVIDER_ONLY_KEYS: &[&str] = &[
    "timeout",
    "headerTimeout",
    "chunkTimeout",
    "transport",
    "tls",
];

pub(crate) fn omit(settings: &Object, keys: &[&str]) -> Object {
    settings
        .iter()
        .filter(|(k, _)| !keys.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// `Provider.nativeSettings`: the provider options, every settings key OpenCode doesn't read itself.
pub fn native_settings(settings: &Object) -> Object {
    omit(settings, SETTINGS_KEYS)
}

/// `Provider.modelSettings`.
pub fn model_settings(settings: Option<&Object>) -> Option<Object> {
    settings.map(|s| omit(s, PROVIDER_ONLY_KEYS))
}

/// `Provider.DEFAULT_TIMEOUT_MS`: applied to `headerTimeout` when settings leave it unset or invalid.
pub const DEFAULT_TIMEOUT_MS: f64 = DEFAULT_HTTP_TIMEOUT_MS;

/// `Provider.DEFAULT_CHUNK_TIMEOUT_MS`: applied to `chunkTimeout` when settings leave it unset or invalid.
pub const DEFAULT_CHUNK_TIMEOUT_MS: f64 = HTTP_CHUNK_TIMEOUT_MS;

/// `Provider.timeout`: one timeout setting; invalid values are dropped.
pub fn timeout(value: Option<&Value>) -> Option<HttpTimeout> {
    value.and_then(HttpTimeout::from_value)
}

/// `Provider.timeouts`: `{timeout?, headerTimeout ?? 300000, chunkTimeout ?? 900000}`.
pub fn timeouts(settings: &Object) -> HttpOptions {
    HttpOptions {
        timeout: timeout(settings.get("timeout")),
        header_timeout: Some(
            timeout(settings.get("headerTimeout"))
                .unwrap_or(HttpTimeout::Millis(DEFAULT_TIMEOUT_MS)),
        ),
        chunk_timeout: Some(
            timeout(settings.get("chunkTimeout"))
                .unwrap_or(HttpTimeout::Millis(DEFAULT_CHUNK_TIMEOUT_MS)),
        ),
        ..Default::default()
    }
}

/// `Provider.encoding`: request body encoding from provider or model settings; invalid values are dropped.
pub fn encoding(settings: &Object) -> Option<RequestEncoding> {
    settings
        .get("encoding")
        .and_then(Value::as_str)
        .and_then(RequestEncoding::parse)
}

/// Convert a header map to a JSON object (for `settings.headers`).
pub fn headers_to_object(headers: &HeaderMap) -> Object {
    headers
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect()
}

/// Read a `Record<string, string>` (non-string values make the whole record invalid).
pub fn headers_from_value(value: &Value) -> Option<HeaderMap> {
    let object = value.as_object()?;
    let mut out = HeaderMap::new();
    for (k, v) in object {
        out.insert(k.clone(), v.as_str()?.to_string());
    }
    Some(out)
}
