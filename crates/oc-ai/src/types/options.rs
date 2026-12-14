//! Generation, cache, HTTP and compatibility options carried by a request.

use super::ProviderOptions;
use crate::json::Object;
use indexmap::IndexMap;
use oc_util::http::ClientTls;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheHintType {
    Ephemeral,
    Persistent,
}

/// `CacheTTL`: a provider cache lifetime such as `"5m"`, `"30m"`, `"1h"` or `"24h"` (models.dev's duration
/// format, `^\d+(ms|s|m|h|d)$`). It is sent as given; each provider accepts its own set, and omitting it
/// keeps the provider default.
pub fn is_cache_ttl(value: &str) -> bool {
    let digits = value.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let unit = &value[digits.len()..];
    !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit())
        && matches!(unit, "ms" | "s" | "m" | "h" | "d")
}

/// `CacheHint`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheHint {
    #[serde(rename = "type")]
    pub kind: CacheHintType,
    /// [`is_cache_ttl`] lifetime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>,
}

impl CacheHint {
    pub fn ephemeral() -> Self {
        Self {
            kind: CacheHintType::Ephemeral,
            ttl: None,
        }
    }
    pub fn with_ttl(ttl: Option<String>) -> Self {
        Self {
            kind: CacheHintType::Ephemeral,
            ttl,
        }
    }
}

/// `CachePolicyObject.messages`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CacheMessages {
    Named(String),
    Tail { tail: u32 },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachePolicyObject {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub messages: Option<CacheMessages>,
    /// Lifetime of the automatic markers ([`is_cache_ttl`]). An object with only `ttl` keeps the automatic
    /// placements; routes without inline markers send it as a request-level cache option where one exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>,
}

/// `CachePolicy = "auto" | "none" | object`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CachePolicy {
    Mode(String),
    Object(CachePolicyObject),
}

impl CachePolicy {
    pub fn auto() -> Self {
        Self::Mode("auto".into())
    }
    pub fn none() -> Self {
        Self::Mode("none".into())
    }
    pub fn is_none(&self) -> bool {
        matches!(self, Self::Mode(m) if m == "none")
    }
    pub fn is_auto(&self) -> bool {
        matches!(self, Self::Mode(m) if m == "auto")
    }
}

/// `GenerationOptions`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerationOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_k: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frequency_penalty: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence_penalty: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<Vec<String>>,
}

impl GenerationOptions {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// `mergeGenerationOptions`: per-field last-defined wins; `None` when every field is undefined.
    pub fn merge(items: &[Option<&GenerationOptions>]) -> Option<GenerationOptions> {
        let mut out = GenerationOptions::default();
        for item in items.iter().flatten() {
            if item.max_tokens.is_some() {
                out.max_tokens = item.max_tokens;
            }
            if item.temperature.is_some() {
                out.temperature = item.temperature;
            }
            if item.top_p.is_some() {
                out.top_p = item.top_p;
            }
            if item.top_k.is_some() {
                out.top_k = item.top_k;
            }
            if item.frequency_penalty.is_some() {
                out.frequency_penalty = item.frequency_penalty;
            }
            if item.presence_penalty.is_some() {
                out.presence_penalty = item.presence_penalty;
            }
            if item.seed.is_some() {
                out.seed = item.seed;
            }
            if item.stop.is_some() {
                out.stop = item.stop.clone();
            }
        }
        if out.is_empty() { None } else { Some(out) }
    }
}

/// Milliseconds (`> 0`) or disabled (`false`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum HttpTimeout {
    Millis(f64),
    Disabled(bool),
}

impl HttpTimeout {
    pub fn millis(&self) -> Option<f64> {
        match self {
            Self::Millis(ms) => Some(*ms),
            Self::Disabled(_) => None,
        }
    }
    pub fn from_value(value: &Value) -> Option<Self> {
        match value {
            Value::Bool(false) => Some(Self::Disabled(false)),
            Value::Number(n) => n.as_f64().filter(|v| *v > 0.0).map(Self::Millis),
            _ => None,
        }
    }
}

/// Applied to `headerTimeout` when a request leaves it unset.
pub const DEFAULT_HTTP_TIMEOUT_MS: f64 = 300_000.0;

/// Applied to `chunkTimeout` when a request leaves it unset. Some providers, such as DeepSeek, have
/// asked clients to allow at least 15 minutes, because their models can stream nothing for minutes
/// while they reason.
pub const DEFAULT_CHUNK_TIMEOUT_MS: f64 = 900_000.0;

/// `RequestEncoding`: `Content-Encoding` for JSON request bodies; `none` sends plain JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RequestEncoding {
    Zstd,
    Gzip,
    None,
}

impl RequestEncoding {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "zstd" => Some(Self::Zstd),
            "gzip" => Some(Self::Gzip),
            "none" => Some(Self::None),
            _ => None,
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Zstd => "zstd",
            Self::Gzip => "gzip",
            Self::None => "none",
        }
    }
}

/// `HttpOptions`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Object>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<IndexMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<IndexMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<HttpTimeout>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_timeout: Option<HttpTimeout>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk_timeout: Option<HttpTimeout>,
    /// Compression for JSON request bodies. Only set it for endpoints known to decode it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<RequestEncoding>,
    /// Client certificate presented to HTTPS endpoints that request one (mutual TLS).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls: Option<ClientTls>,
}

fn merge_string_maps(
    items: &[Option<&IndexMap<String, String>>],
) -> Option<IndexMap<String, String>> {
    let defined: Vec<_> = items.iter().flatten().collect();
    if defined.is_empty() {
        return None;
    }
    if defined.len() == 1 {
        return Some((*defined[0]).clone());
    }
    let mut out = IndexMap::new();
    for item in defined {
        for (k, v) in item.iter() {
            out.insert(k.clone(), v.clone());
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

impl HttpOptions {
    pub fn headers(headers: IndexMap<String, String>) -> Self {
        Self {
            headers: Some(headers),
            ..Default::default()
        }
    }

    /// `mergeHttpOptions`.
    pub fn merge(items: &[Option<&HttpOptions>]) -> Option<HttpOptions> {
        let body = crate::json::merge_records(
            &items
                .iter()
                .map(|i| i.and_then(|h| h.body.as_ref()))
                .collect::<Vec<_>>(),
        );
        let headers = merge_string_maps(
            &items
                .iter()
                .map(|i| i.and_then(|h| h.headers.as_ref()))
                .collect::<Vec<_>>(),
        );
        let query = merge_string_maps(
            &items
                .iter()
                .map(|i| i.and_then(|h| h.query.as_ref()))
                .collect::<Vec<_>>(),
        );
        let last = |f: fn(&HttpOptions) -> Option<HttpTimeout>| {
            items.iter().rev().flatten().find_map(|h| f(h))
        };
        let timeout = last(|h| h.timeout);
        let header_timeout = last(|h| h.header_timeout);
        let chunk_timeout = last(|h| h.chunk_timeout);
        let encoding = items.iter().rev().flatten().find_map(|h| h.encoding);
        let tls = items.iter().rev().flatten().find_map(|h| h.tls.clone());
        if body.is_none()
            && headers.is_none()
            && query.is_none()
            && timeout.is_none()
            && header_timeout.is_none()
            && chunk_timeout.is_none()
            && encoding.is_none()
            && tls.is_none()
        {
            return None;
        }
        Some(HttpOptions {
            body,
            headers,
            query,
            timeout,
            header_timeout,
            chunk_timeout,
            encoding,
            tls,
        })
    }
}

/// `LanguageModelCompatibility`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Compatibility {
    /// `"gemini" | "moonshot" | "none"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sanitizer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_reasoning: Option<bool>,
    /// `"max_completion_tokens" | "max_tokens"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens_field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_finish_reason: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_assistant_after_tool: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_store: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_strict_mode: Option<bool>,
    /// Accepts `prompt_cache_key` in the request body. Chat omits the key unless this is true; other
    /// protocols omit it only when this is false. Session-affinity headers still flow regardless.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_prompt_cache_key: Option<bool>,
    /// Request usage in the stream with `stream_options.include_usage`. Defaults to true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_usage: Option<bool>,
    /// `"anthropic" | "alibaba"`: prompt-cache marker syntax the endpoint accepts. Overrides the route
    /// default; both send `cache_control`, and `alibaba` skips tool definitions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zai_tool_stream: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_signature: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_thinking_block_binding: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_effort_updates: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_system_updates: Option<bool>,
    /// `"assets" | "state" | "root"`: where a System One decision host reads media (models.dev
    /// `compatibility.media_input`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_input: Option<String>,
}

impl Compatibility {
    /// Shallow merge: fields set in `over` win.
    pub fn merged(&self, over: &Compatibility) -> Compatibility {
        macro_rules! pick {
            ($($f:ident),*) => { Compatibility { $($f: over.$f.clone().or_else(|| self.$f.clone())),* } };
        }
        pick!(
            sanitizer,
            reasoning_field,
            require_reasoning,
            max_tokens_field,
            require_finish_reason,
            require_assistant_after_tool,
            supports_store,
            supports_strict_mode,
            supports_prompt_cache_key,
            stream_usage,
            cache_format,
            zai_tool_stream,
            require_signature,
            supports_thinking_block_binding,
            supports_effort_updates,
            supports_system_updates,
            media_input
        )
    }
}

/// `LanguageModelDefaults` (also used as route defaults).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelDefaults {
    pub generation: Option<GenerationOptions>,
    pub provider_options: Option<ProviderOptions>,
    pub http: Option<HttpOptions>,
}
