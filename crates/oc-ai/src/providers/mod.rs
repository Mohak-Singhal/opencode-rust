//! Native provider packages (`packages/ai/src/providers/*.ts`): `settings → LanguageModel`.
//!
//! [`language_model`] is the entry point used by the catalog resolver. `package` is a native entrypoint
//! such as `"@opencode/ai/providers/anthropic"`; `settings` is the flat settings record: connection keys
//! (`apiKey`, `baseURL`, `headers`, `body`, plus provider-specific keys like `region`, `project`,
//! `resourceName`) and everything else becomes provider options for the route's protocol.

#[cfg(test)]
mod google_env_tests;
pub mod media;
pub mod wrappers;

use crate::error::ProviderConfigurationError;
use crate::json::{Object, merge_records};
use crate::protocols::{
    Protocol, mistral_chat, open_responses as orp, openai_chat as oc, openai_chat_variants as ocv,
    options,
};
use crate::route::auth::{self};
use crate::route::framing::Framing;
use crate::route::{Auth, Endpoint, Headers, LanguageModel, Route, RouteDefaults};
use crate::types::{Compatibility, GenerationOptions, HttpOptions};
use indexmap::IndexMap;
use serde_json::{Value, json};
use std::sync::Arc;

mod azure;
mod bedrock;
mod first_party;
mod gateways;
mod google;
mod hosted;
pub mod proxy_gateways;

use azure::{azure, azure_messages};
use bedrock::{amazon_bedrock, mantle};
use first_party::{anthropic, anthropic_compatible, openai, openai_compatible};
use gateways::{cloudflare_gateway, cloudflare_workers, vercel};
pub use google::GOOGLE_API_KEY_ENV;
use google::{
    google, vertex_gemini, vertex_interactions, vertex_messages, vertex_mistral, vertex_openapi,
};
pub(crate) use hosted::alibaba_host;
pub use hosted::xai_chat_route;
use hosted::{alibaba, cohere, meta, minimax, moonshot, venice, xai, zai_coding};

pub const PREFIX: &str = "@opencode/ai/providers/";

type Result<T> = std::result::Result<T, ProviderConfigurationError>;

/// Flat settings with connection keys taken out; the remainder are provider options.
pub struct Settings {
    rest: Object,
}

impl Settings {
    pub fn new(settings: &Object) -> Self {
        Self {
            rest: settings.clone(),
        }
    }
    pub fn peek(&self, key: &str) -> Option<&Value> {
        self.rest.get(key)
    }
    pub fn take(&mut self, key: &str) -> Option<Value> {
        self.rest.shift_remove(key).filter(|v| !v.is_null())
    }
    pub fn string(&mut self, key: &str) -> Option<String> {
        self.take(key).and_then(|v| match v {
            Value::String(s) => Some(s),
            Value::Number(n) => Some(n.to_string()),
            Value::Bool(b) => Some(b.to_string()),
            _ => None,
        })
    }
    pub fn headers(&mut self) -> Option<IndexMap<String, String>> {
        let v = self.take("headers")?;
        let o = v.as_object()?;
        Some(
            o.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect(),
        )
    }
    pub fn body(&mut self) -> Option<Object> {
        self.take("body").and_then(|v| v.as_object().cloned())
    }
    pub fn options(self) -> Object {
        self.rest
    }
}

/// Common route defaults: headers, body overlay, provider options.
struct Defaults {
    headers: Option<IndexMap<String, String>>,
    body: Option<Object>,
    provider_options: Object,
    generation: Option<GenerationOptions>,
}

impl Defaults {
    fn from(settings: &mut Settings) -> Self {
        Self {
            headers: settings.headers(),
            body: settings.body(),
            provider_options: Object::new(),
            generation: None,
        }
    }
    fn apply(&self, route: Route) -> Route {
        self.apply_with_po(route, self.provider_options.clone())
    }
    fn apply_with_po(&self, route: Route, provider_options: Object) -> Route {
        route.defaults(RouteDefaults {
            headers: self.headers.clone(),
            generation: self.generation.clone(),
            provider_options: Some(provider_options),
            http: self.body.clone().map(|b| HttpOptions {
                body: Some(b),
                ..Default::default()
            }),
        })
    }
    /// `withOpenAIOptions(modelID, defaults)`.
    fn apply_openai(&self, route: Route, model_id: &str) -> Route {
        let base = options::openai_default_provider_options(model_id);
        let merged =
            merge_records(&[Some(&base), Some(&self.provider_options)]).unwrap_or_default();
        self.apply_with_po(route, merged)
    }
}

fn bearer(api_key: Option<String>, env: &[&str]) -> Arc<dyn Auth> {
    auth::bearer_options(api_key, env)
}

fn model(route: Route, id: &str) -> Result<LanguageModel> {
    route.model(id)
}

fn with_compat(m: LanguageModel, compat: Compatibility) -> LanguageModel {
    m.with_compatibility(compat)
}

fn chat_route(
    id: &str,
    provider: &str,
    key: &str,
    base: Option<&str>,
    protocol: Arc<dyn Protocol>,
) -> Route {
    Route::new(
        id,
        protocol,
        Endpoint::new(base, "/chat/completions"),
        Framing::SseWithDone,
    )
    .initial_provider(provider, Some(key))
}

fn responses_route(
    id: &str,
    provider: &str,
    key: &str,
    base: Option<&str>,
    protocol: Arc<dyn Protocol>,
) -> Route {
    Route::new(id, protocol, Endpoint::new(base, orp::PATH), Framing::Sse)
        .initial_provider(provider, Some(key))
}

fn anthropic_version() -> impl Fn(&crate::types::LLMRequest) -> Headers + Send + Sync + 'static {
    |_| {
        let mut h = Headers::new();
        h.insert("anthropic-version".into(), "2023-06-01".into());
        h
    }
}

fn compat(pairs: Value) -> Compatibility {
    serde_json::from_value(pairs).unwrap_or_default()
}

/// Build a language model for a native provider package.
pub fn language_model(package: &str, model_id: &str, settings: &Object) -> Result<LanguageModel> {
    let name = package.strip_prefix(PREFIX).unwrap_or(package);
    let mut s = Settings::new(settings);
    match name {
        "anthropic" => anthropic(model_id, &mut s),
        "anthropic-compatible" => anthropic_compatible(model_id, &mut s),
        "openai" | "openai/responses" => openai(model_id, &mut s, false),
        "openai/chat" => openai(model_id, &mut s, true),
        "openai-compatible" => openai_compatible(model_id, &mut s, false),
        "openai-compatible/responses" | "openai-compatible-responses" => {
            openai_compatible(model_id, &mut s, true)
        }
        "azure" | "azure/responses" => azure(model_id, &mut s, false),
        "azure/chat" => azure(model_id, &mut s, true),
        "azure/messages" => azure_messages(model_id, &mut s),
        "amazon-bedrock" => amazon_bedrock(model_id, &mut s),
        "amazon-bedrock/mantle" | "amazon-bedrock/mantle/responses" | "amazon-bedrock-mantle" => {
            mantle(model_id, &mut s, "responses")
        }
        "amazon-bedrock/mantle/chat" => mantle(model_id, &mut s, "chat"),
        "amazon-bedrock/mantle/messages" => mantle(model_id, &mut s, "messages"),
        "google" => google(model_id, &mut s, false),
        "google/interactions" => google(model_id, &mut s, true),
        "google-vertex" | "google-vertex/gemini" => vertex_gemini(model_id, &mut s),
        "google-vertex/interactions" | "google-vertex-interactions" => {
            vertex_interactions(model_id, &mut s)
        }
        "google-vertex/messages" | "google-vertex-messages" => vertex_messages(model_id, &mut s),
        "google-vertex/chat" | "google-vertex-chat" => vertex_openapi(model_id, &mut s, false),
        "google-vertex/responses" | "google-vertex-responses" => {
            vertex_openapi(model_id, &mut s, true)
        }
        "google-vertex/mistral" | "google-vertex-mistral" => vertex_mistral(model_id, &mut s),
        "mistral" => {
            let api_key = s.string("apiKey");
            let base = s.string("baseURL");
            let mut d = Defaults::from(&mut s);
            d.provider_options = s.options();
            let route = d
                .apply(mistral_chat::route())
                .base_url(Some(
                    base.unwrap_or_else(|| mistral_chat::DEFAULT_BASE_URL.into()),
                ))
                .auth(bearer(api_key, &["MISTRAL_API_KEY"]));
            model(route, model_id)
        }
        "cohere" | "cohere/chat" => cohere(model_id, &mut s, name == "cohere/chat"),
        "xai" => xai(model_id, &mut s),
        "groq" => simple_chat(
            model_id,
            &mut s,
            "groq-chat",
            "groq",
            "https://api.groq.com/openai/v1",
            &["GROQ_API_KEY"],
            Arc::new(wrappers::GroqChat),
            compat(
                json!({"maxTokensField": "max_completion_tokens", "reasoningField": "reasoning", "requireReasoning": false, "supportsStrictMode": false}),
            ),
        ),
        "deepseek" => simple_chat(
            model_id,
            &mut s,
            "deepseek-chat",
            "deepseek",
            "https://api.deepseek.com/v1",
            &["DEEPSEEK_API_KEY"],
            oc::protocol(),
            compat(json!({"maxTokensField": "max_tokens"})),
        ),
        "cerebras" => simple_chat(
            model_id,
            &mut s,
            "cerebras-chat",
            "cerebras",
            "https://api.cerebras.ai/v1",
            &["CEREBRAS_API_KEY"],
            oc::protocol(),
            compat(
                json!({"maxTokensField": "max_tokens", "reasoningField": "reasoning", "supportsPromptCacheKey": true}),
            ),
        ),
        "deepinfra" => {
            if let Some(Value::String(b)) = s.rest.get("baseURL").cloned() {
                let root = b.trim_end_matches('/').to_string();
                let fixed = if root.ends_with("/openai") {
                    root
                } else {
                    format!("{root}/openai")
                };
                s.rest.insert("baseURL".into(), json!(fixed));
            }
            simple_chat(
                model_id,
                &mut s,
                "deepinfra-chat",
                "deepinfra",
                "https://api.deepinfra.com/v1/openai",
                &["DEEPINFRA_API_KEY"],
                oc::protocol(),
                compat(
                    json!({"maxTokensField": "max_tokens", "reasoningField": "reasoning_content", "supportsPromptCacheKey": true}),
                ),
            )
        }
        "togetherai" => simple_chat(
            model_id,
            &mut s,
            "togetherai-chat",
            "togetherai",
            "https://api.together.xyz/v1",
            &["TOGETHER_API_KEY", "TOGETHER_AI_API_KEY"],
            oc::protocol(),
            compat(json!({"maxTokensField": "max_tokens", "supportsStrictMode": false})),
        ),
        "fireworks" => simple_chat(
            model_id,
            &mut s,
            "fireworks-chat",
            "fireworks",
            "https://api.fireworks.ai/inference/v1",
            &["FIREWORKS_API_KEY"],
            oc::protocol(),
            compat(json!({"supportsPromptCacheKey": true})),
        ),
        "baseten" => simple_chat(
            model_id,
            &mut s,
            "baseten-chat",
            "baseten",
            "https://inference.baseten.co/v1",
            &["BASETEN_API_KEY"],
            oc::protocol(),
            Compatibility::default(),
        ),
        "digitalocean" => {
            // upstream always sets `http: { body }` (an undefined body is a no-op)
            simple_chat(
                model_id,
                &mut s,
                "digitalocean",
                "digitalocean",
                "https://inference.do-ai.run/v1",
                &[
                    "DIGITALOCEAN_ACCESS_TOKEN",
                    "DIGITALOCEAN_API_KEY",
                    "DO_INFERENCE_API_KEY",
                ],
                wrappers::digitalocean_protocol(),
                compat(json!({"supportsPromptCacheKey": true})),
            )
        }
        "openrouter/responses" => gateway_responses(
            model_id,
            &mut s,
            "openrouter-responses",
            "openrouter",
            "https://openrouter.ai/api/v1",
            &["OPENROUTER_API_KEY"],
        ),
        "digitalocean/responses" => gateway_responses(
            model_id,
            &mut s,
            "digitalocean-responses",
            "digitalocean",
            "https://inference.do-ai.run/v1",
            &[
                "DIGITALOCEAN_ACCESS_TOKEN",
                "DIGITALOCEAN_API_KEY",
                "DO_INFERENCE_API_KEY",
            ],
        ),
        "venice/responses" => gateway_responses(
            model_id,
            &mut s,
            "venice-responses",
            "venice",
            "https://api.venice.ai/api/v1",
            &["VENICE_API_KEY"],
        ),
        "openrouter" => simple_chat(
            model_id,
            &mut s,
            "openrouter",
            "openrouter",
            "https://openrouter.ai/api/v1",
            &["OPENROUTER_API_KEY"],
            Arc::new(wrappers::OpenRouter),
            compat(json!({"supportsPromptCacheKey": true})),
        ),
        "venice" => venice(model_id, &mut s),
        "zai" | "zai/chat" => {
            let api_key = s.string("apiKey");
            let base = s.string("baseURL");
            let mut d = Defaults::from(&mut s);
            d.provider_options = s.options();
            let route = d
                .apply(chat_route(
                    "zai-chat",
                    "zai",
                    "zai",
                    Some("https://api.z.ai/api/paas/v4"),
                    ocv::zai_protocol(),
                ))
                .base_url(base)
                .auth(bearer(api_key, &["ZAI_API_KEY"]));
            Ok(with_compat(
                model(route, model_id)?,
                ocv::zai_compatibility(),
            ))
        }
        "zai-coding-plan"
        | "zai-coding-plan/chat"
        | "zai-coding-plan/messages"
        | "zai-coding-plan/responses" => zai_coding(model_id, &mut s, name),
        "moonshot/chat" | "moonshot/messages" | "moonshot/responses" | "moonshot" => {
            moonshot(model_id, &mut s, name)
        }
        "minimax/chat" | "minimax/messages" | "minimax/responses" | "minimax" => {
            minimax(model_id, &mut s, name)
        }
        "meta/chat" | "meta/messages" | "meta/responses" | "meta" => meta(model_id, &mut s, name),
        "alibaba/chat" | "alibaba/messages" | "alibaba/responses" | "alibaba" => {
            alibaba(model_id, &mut s, name)
        }
        "vercel-ai-gateway"
        | "vercel-ai-gateway/chat"
        | "vercel-ai-gateway/messages"
        | "vercel-ai-gateway/responses" => vercel(model_id, &mut s, name),
        "cloudflare-ai-gateway" => cloudflare_gateway(model_id, &mut s),
        "cloudflare-workers-ai" => cloudflare_workers(model_id, &mut s),
        "bifrost" => proxy_gateways::bifrost(model_id, &mut s),
        "kong" => proxy_gateways::kong(model_id, &mut s),
        "portkey" => proxy_gateways::portkey(model_id, &mut s),
        _ => Err(ProviderConfigurationError::new(
            package,
            format!("Provider package {package} is not installed"),
        )),
    }
}

/// Generic OpenAI-Chat-family provider (`baseten`, `cerebras`, `deepseek`, ... ).
#[allow(clippy::too_many_arguments)]
fn simple_chat(
    model_id: &str,
    s: &mut Settings,
    route_id: &str,
    provider: &str,
    base: &str,
    env: &[&str],
    protocol: Arc<dyn Protocol>,
    compatibility: Compatibility,
) -> Result<LanguageModel> {
    let api_key = s.string("apiKey");
    let base_url = s.string("baseURL").unwrap_or_else(|| base.into());
    let mut d = Defaults::from(s);
    d.provider_options = std::mem::take(&mut s.rest);
    let route = d
        .apply(chat_route(
            route_id,
            provider,
            provider,
            Some(base),
            protocol,
        ))
        .base_url(Some(base_url))
        .auth(bearer(api_key, env));
    let m = model(route, model_id)?;
    Ok(if compatibility == Compatibility::default() {
        m
    } else {
        with_compat(m, compatibility)
    })
}

/// The Open Responses routes of OpenRouter, DigitalOcean and Venice (`<provider>/responses`): `POST
/// <baseURL>/responses`, the chat route's auth, and stateless encrypted reasoning by default.
fn gateway_responses(
    model_id: &str,
    s: &mut Settings,
    route_id: &str,
    provider: &str,
    base: &str,
    env: &[&str],
) -> Result<LanguageModel> {
    let api_key = s.string("apiKey");
    let base_url = s.string("baseURL").unwrap_or_else(|| base.into());
    // Venice's endpoint query (`queryParams`) applies to both of its routes.
    let query: Option<IndexMap<String, String>> = if provider == "venice" {
        s.take("queryParams").and_then(|q| {
            q.as_object().map(|o| {
                o.iter()
                    .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
                    .collect()
            })
        })
    } else {
        None
    };
    let mut d = Defaults::from(s);
    d.provider_options = std::mem::take(&mut s.rest);
    let defaults = json!({"store": false, "include": ["reasoning.encrypted_content"]});
    // OpenRouter's Responses route adds its shared options to the Open Responses body.
    let protocol: Arc<dyn Protocol> = if provider == "openrouter" {
        Arc::new(wrappers::OpenRouterResponses)
    } else {
        orp::protocol()
    };
    let merged =
        merge_records(&[defaults.as_object(), Some(&d.provider_options)]).unwrap_or_default();
    let mut route = d
        .apply_with_po(
            responses_route(route_id, provider, provider, Some(base), protocol),
            merged,
        )
        .base_url(Some(base_url))
        .auth(bearer(api_key, env));
    if let Some(q) = query {
        route = route.query(q);
    }
    model(route, model_id)
}

#[cfg(test)]
mod tests;
