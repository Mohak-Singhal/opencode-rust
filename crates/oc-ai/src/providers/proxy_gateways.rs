//! OpenAI-compatible AI gateway providers matching upstream
//! `packages/core/src/plugin/provider/{bifrost,kong,portkey}.ts`:
//! - **Bifrost**: virtual key in `x-bf-vk` (`BIFROST_API_KEY`, `BIFROST_BASE_URL`).
//! - **Kong AI Gateway**: key-auth in `apikey` (`KONG_API_KEY`, `KONG_BASE_URL`).
//! - **Portkey**: API key in `x-portkey-api-key` (`PORTKEY_API_KEY`, `PORTKEY_BASE_URL`,
//!   default `https://api.portkey.ai/v1`).

use super::{Defaults, Result, Settings, chat_route, model};
use crate::protocols::openai_chat as oc;
use crate::route::{LanguageModel, auth};
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use std::sync::LazyLock;

pub const BIFROST_API_KEY_ENV: &[&str] = &["BIFROST_API_KEY"];
pub const BIFROST_BASE_URL_ENV: &str = "BIFROST_BASE_URL";
pub const BIFROST_KEY_HEADER: &str = "x-bf-vk";

pub const KONG_API_KEY_ENV: &[&str] = &["KONG_API_KEY"];
pub const KONG_BASE_URL_ENV: &str = "KONG_BASE_URL";
pub const KONG_KEY_HEADER: &str = "apikey";

pub const PORTKEY_CLOUD_URL: &str = "https://api.portkey.ai";
pub const PORTKEY_API_KEY_ENV: &[&str] = &["PORTKEY_API_KEY"];
pub const PORTKEY_BASE_URL_ENV: &str = "PORTKEY_BASE_URL";
pub const PORTKEY_KEY_HEADER: &str = "x-portkey-api-key";

static BIFROST_NON_CHAT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)embed|rerank|moderation|whisper|transcri|tts|dall-e|image|audio|realtime|speech|container",
    )
    .expect("valid bifrost non-chat regex")
});

static PORTKEY_NON_CHAT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)embed|rerank|moderation|whisper|transcribe|tts|dall-e|image-gen")
        .expect("valid portkey non-chat regex")
});

/// A discovered model entry from a gateway's `/models` endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct DiscoveredModel {
    pub id: String,
    #[serde(default)]
    pub context_length: Option<i64>,
    #[serde(default)]
    pub max_input_tokens: Option<i64>,
    #[serde(default)]
    pub max_output_tokens: Option<i64>,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub canonical_slug: Option<String>,
}

/// Normalize a Bifrost base URL: strip trailing slashes and ensure a single `/v1` suffix.
pub fn normalize_versioned_base_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    let root = trimmed.strip_suffix("/v1").unwrap_or(trimmed);
    format!("{root}/v1")
}

/// Normalize a Kong gateway route URL (strip trailing slashes without appending `/v1`).
pub fn normalize_kong_base_url(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_string()
}

/// Return true if a model ID looks like a non-chat model for Bifrost discovery.
pub fn is_bifrost_non_chat(id: &str) -> bool {
    BIFROST_NON_CHAT.is_match(id)
}

/// Return true if a model ID looks like a non-chat model for Portkey discovery.
pub fn is_portkey_non_chat(id: &str) -> bool {
    PORTKEY_NON_CHAT.is_match(id)
}

/// Parse an OpenAI-style `{ "data": [ { "id": ... } ] }` model list response,
/// optionally filtering non-chat model IDs.
pub fn parse_gateway_models(
    body: &Value,
    filter_non_chat: Option<fn(&str) -> bool>,
) -> Vec<DiscoveredModel> {
    let Some(items) = body.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let Ok(model) = serde_json::from_value::<DiscoveredModel>(item.clone()) else {
            continue;
        };
        if model.id.trim().is_empty() {
            continue;
        }
        if filter_non_chat.is_some_and(|pred| pred(&model.id)) {
            continue;
        }
        out.push(model);
    }
    out
}

/// Build the OpenAI-compatible `LanguageModel` for Bifrost (`x-bf-vk` auth header).
pub(super) fn bifrost(model_id: &str, s: &mut Settings) -> Result<LanguageModel> {
    let api_key = s.string("apiKey");
    let raw_base = s.string("baseURL").or_else(|| {
        std::env::var(BIFROST_BASE_URL_ENV)
            .ok()
            .filter(|v| !v.is_empty())
    });
    let base_url = raw_base.map(|b| normalize_versioned_base_url(&b));
    let mut d = Defaults::from(s);
    d.provider_options = std::mem::take(&mut s.rest);
    let credential = auth::key_credential(api_key, BIFROST_API_KEY_ENV);
    let route = d
        .apply(chat_route(
            "bifrost",
            "bifrost",
            "bifrost",
            None,
            oc::protocol(),
        ))
        .base_url(base_url)
        .auth(auth::header(BIFROST_KEY_HEADER, credential));
    model(route, model_id)
}

/// Build the OpenAI-compatible `LanguageModel` for Kong AI Gateway (`apikey` auth header).
pub(super) fn kong(model_id: &str, s: &mut Settings) -> Result<LanguageModel> {
    let api_key = s.string("apiKey");
    let raw_base = s.string("baseURL").or_else(|| {
        std::env::var(KONG_BASE_URL_ENV)
            .ok()
            .filter(|v| !v.is_empty())
    });
    let base_url = raw_base.map(|b| normalize_kong_base_url(&b));
    let mut d = Defaults::from(s);
    d.provider_options = std::mem::take(&mut s.rest);
    let credential = auth::key_credential(api_key, KONG_API_KEY_ENV);
    let route = d
        .apply(chat_route("kong", "kong", "kong", None, oc::protocol()))
        .base_url(base_url)
        .auth(auth::header(KONG_KEY_HEADER, credential));
    model(route, model_id)
}

/// Build the OpenAI-compatible `LanguageModel` for Portkey (`x-portkey-api-key` auth header).
pub(super) fn portkey(model_id: &str, s: &mut Settings) -> Result<LanguageModel> {
    let api_key = s.string("apiKey");
    let raw_base = s
        .string("baseURL")
        .or_else(|| {
            std::env::var(PORTKEY_BASE_URL_ENV)
                .ok()
                .filter(|v| !v.is_empty())
        })
        .unwrap_or_else(|| PORTKEY_CLOUD_URL.to_string());
    let base_url = normalize_versioned_base_url(&raw_base);
    let mut d = Defaults::from(s);
    d.provider_options = std::mem::take(&mut s.rest);
    let credential = auth::key_credential(api_key, PORTKEY_API_KEY_ENV);
    let route = d
        .apply(chat_route(
            "portkey",
            "portkey",
            "portkey",
            None,
            oc::protocol(),
        ))
        .base_url(Some(base_url))
        .auth(auth::header(PORTKEY_KEY_HEADER, credential));
    model(route, model_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::Object;
    use crate::providers::language_model;
    use serde_json::json;

    #[test]
    fn normalizes_gateway_base_urls() {
        assert_eq!(
            normalize_versioned_base_url("http://localhost:8080/"),
            "http://localhost:8080/v1"
        );
        assert_eq!(
            normalize_versioned_base_url("https://api.portkey.ai/v1/"),
            "https://api.portkey.ai/v1"
        );
        assert_eq!(
            normalize_kong_base_url("https://kong.example/llm/"),
            "https://kong.example/llm"
        );
    }

    #[test]
    fn filters_non_chat_and_parses_gateway_models() {
        let payload = json!({
            "data": [
                { "id": "openai/gpt-5", "context_length": 400000, "max_output_tokens": 128000 },
                { "id": "openai/text-embedding-3-large" },
                { "id": "openai/whisper-1" },
                { "id": "anthropic/claude-sonnet-4", "slug": "claude-sonnet-4" },
                { "id": "   " }
            ]
        });
        let bifrost = parse_gateway_models(&payload, Some(is_bifrost_non_chat));
        assert_eq!(bifrost.len(), 2);
        assert_eq!(bifrost[0].id, "openai/gpt-5");
        assert_eq!(bifrost[0].context_length, Some(400000));
        assert_eq!(bifrost[1].id, "anthropic/claude-sonnet-4");

        let portkey = parse_gateway_models(&payload, Some(is_portkey_non_chat));
        assert_eq!(portkey.len(), 2);

        let kong = parse_gateway_models(&payload, None);
        assert_eq!(kong.len(), 4);
    }

    #[test]
    fn builds_bifrost_kong_portkey_language_models() {
        let mut bifrost_settings = Object::new();
        bifrost_settings.insert("apiKey".into(), json!("bf-vk-123"));
        bifrost_settings.insert("baseURL".into(), json!("http://localhost:8080"));
        let b = language_model(
            "@opencode/ai/providers/bifrost",
            "openai/gpt-5",
            &bifrost_settings,
        )
        .expect("bifrost model");
        assert_eq!(b.provider, "bifrost");
        assert_eq!(b.id, "openai/gpt-5");

        let mut kong_settings = Object::new();
        kong_settings.insert("apiKey".into(), json!("kong-key-456"));
        kong_settings.insert("baseURL".into(), json!("https://kong.example/ai"));
        let k = language_model("@opencode/ai/providers/kong", "gpt-5", &kong_settings)
            .expect("kong model");
        assert_eq!(k.provider, "kong");
        assert_eq!(k.id, "gpt-5");

        let mut portkey_settings = Object::new();
        portkey_settings.insert("apiKey".into(), json!("pk-789"));
        let p = language_model(
            "@opencode/ai/providers/portkey",
            "@openai/gpt-5",
            &portkey_settings,
        )
        .expect("portkey model");
        assert_eq!(p.provider, "portkey");
        assert_eq!(p.id, "@openai/gpt-5");
    }
}
