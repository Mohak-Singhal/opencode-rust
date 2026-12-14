//! Single-vendor hosted packages: Cohere, xAI, Venice, Z.ai, Moonshot, MiniMax, Meta and Alibaba.

use super::{
    Defaults, Result, Settings, anthropic_version, bearer, chat_route, compat, model,
    responses_route, with_compat, wrappers,
};
use crate::error::ProviderConfigurationError;
use crate::json::Object;
use crate::protocols::anthropic_messages as am;
use crate::protocols::cohere_chat;
use crate::protocols::open_responses as orp;
use crate::protocols::openai_chat as oc;
use crate::protocols::openai_chat_variants as ocv;
use crate::protocols::responses_variants as rv;
use crate::route::framing::Framing;
use crate::route::{Endpoint, Headers, LanguageModel, Route};
use indexmap::IndexMap;
use serde_json::json;
use std::sync::Arc;

pub(super) fn cohere(model_id: &str, s: &mut Settings, chat: bool) -> Result<LanguageModel> {
    let api_key = s.string("apiKey");
    let base = s.string("baseURL");
    let mut d = Defaults::from(s);
    d.provider_options = std::mem::take(&mut s.rest);
    let auth = bearer(api_key, &["COHERE_API_KEY"]);
    if chat {
        let route = chat_route(
            "cohere-chat-completions",
            "cohere",
            "cohere",
            Some("https://api.cohere.ai/compatibility/v1"),
            oc::protocol(),
        );
        let route = d
            .apply(route)
            .base_url(Some(base.unwrap_or_else(|| {
                "https://api.cohere.ai/compatibility/v1".into()
            })))
            .auth(auth);
        return Ok(with_compat(
            model(route, model_id)?,
            compat(
                json!({"maxTokensField": "max_tokens", "reasoningField": "reasoning_content", "supportsStrictMode": false}),
            ),
        ));
    }
    let route = d
        .apply(cohere_chat::route())
        .base_url(Some(
            base.unwrap_or_else(|| cohere_chat::DEFAULT_BASE_URL.into()),
        ))
        .auth(auth);
    model(route, model_id)
}

pub(super) fn xai(model_id: &str, s: &mut Settings) -> Result<LanguageModel> {
    let api_key = s.string("apiKey");
    let base = s
        .string("baseURL")
        .unwrap_or_else(|| "https://api.x.ai/v1".into());
    let mut d = Defaults::from(s);
    d.provider_options = std::mem::take(&mut s.rest);
    let channel = crate::protocols::open_responses_channel::ChannelOptions::new(
        "xai-responses",
        "xAI Responses",
        Some(24 * 60 * 1000),
    )
    .continuation(crate::protocols::open_responses_channel::xai_continuation);
    let route = responses_route(
        "xai-responses",
        "xai",
        "xai",
        Some("https://api.x.ai/v1"),
        rv::xai_protocol(),
    )
    .with_provider_options(orp::default_options())
    .channel(Some(channel));
    model(
        d.apply(route)
            .base_url(Some(base))
            .auth(bearer(api_key, &["XAI_API_KEY"])),
        model_id,
    )
}

/// `xai-chat` route (`x-grok-conv-id` session header).
pub fn xai_chat_route() -> Route {
    chat_route(
        "xai-chat",
        "xai",
        "xai",
        Some("https://api.x.ai/v1"),
        oc::protocol(),
    )
    .headers_fn(|request| {
        let mut h = Headers::new();
        if let Some(k) = request.prompt_cache_key.as_ref().filter(|k| !k.is_empty()) {
            h.insert("x-grok-conv-id".into(), k.clone());
        }
        h
    })
}

pub(super) fn venice(model_id: &str, s: &mut Settings) -> Result<LanguageModel> {
    let api_key = s.string("apiKey");
    let base = s.string("baseURL");
    let query: Option<IndexMap<String, String>> = s.take("queryParams").and_then(|q| {
        q.as_object().map(|o| {
            o.iter()
                .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
                .collect()
        })
    });
    let mut d = Defaults::from(s);
    d.provider_options = std::mem::take(&mut s.rest);
    let mut route = d
        .apply(chat_route(
            "venice-chat",
            "venice",
            "venice",
            Some("https://api.venice.ai/api/v1"),
            ocv::venice_protocol(),
        ))
        .base_url(base)
        .auth(bearer(api_key, &["VENICE_API_KEY"]));
    if let Some(q) = query {
        route = route.query(q);
    }
    Ok(with_compat(
        model(route, model_id)?,
        ocv::venice_compatibility(),
    ))
}

pub(super) fn zai_coding(model_id: &str, s: &mut Settings, name: &str) -> Result<LanguageModel> {
    let api_key = s.string("apiKey");
    let base = s.string("baseURL");
    let mut d = Defaults::from(s);
    d.provider_options = std::mem::take(&mut s.rest);
    let auth = bearer(api_key, &["ZAI_API_KEY"]);
    match name {
        "zai-coding-plan/messages" => {
            let route = Route::new(
                "zai-coding-messages",
                am::zai_protocol(),
                Endpoint::new(Some("https://api.z.ai/api/anthropic/v1"), "/messages"),
                am::framing(),
            )
            .initial_provider("zai-coding-plan", Some("zai"))
            .headers_fn(anthropic_version());
            Ok(with_compat(
                model(d.apply(route).base_url(base).auth(auth), model_id)?,
                compat(json!({"requireSignature": false})),
            ))
        }
        "zai-coding-plan/responses" => {
            let route = responses_route(
                "zai-coding-responses",
                "zai-coding-plan",
                "zai",
                Some("https://api.z.ai/api/v1"),
                orp::protocol(),
            );
            model(d.apply(route).base_url(base).auth(auth), model_id)
        }
        _ => {
            let route = chat_route(
                "zai-coding-chat",
                "zai-coding-plan",
                "zai",
                Some("https://api.z.ai/api/coding/paas/v4"),
                ocv::zai_protocol(),
            );
            Ok(with_compat(
                model(d.apply(route).base_url(base).auth(auth), model_id)?,
                ocv::zai_compatibility(),
            ))
        }
    }
}

pub(super) fn moonshot(model_id: &str, s: &mut Settings, name: &str) -> Result<LanguageModel> {
    let api_key = s.string("apiKey");
    let base = s.string("baseURL");
    let mut d = Defaults::from(s);
    d.provider_options = std::mem::take(&mut s.rest);
    let auth = bearer(api_key, &["MOONSHOT_API_KEY", "MOONSHOTAI_API_KEY"]);
    match name {
        "moonshot/messages" => {
            let route = Route::new(
                "moonshot-messages",
                am::protocol(),
                Endpoint::new(Some("https://api.moonshot.ai/anthropic/v1"), "/messages"),
                am::framing(),
            )
            .initial_provider("moonshotai", Some("moonshot"));
            Ok(with_compat(
                model(d.apply(route).base_url(base).auth(auth), model_id)?,
                compat(json!({"requireSignature": false, "sanitizer": "moonshot"})),
            ))
        }
        "moonshot/responses" => {
            let route = responses_route(
                "moonshot-responses",
                "moonshotai",
                "moonshot",
                Some("https://api.moonshot.ai/v1"),
                orp::protocol(),
            );
            Ok(with_compat(
                model(d.apply(route).base_url(base).auth(auth), model_id)?,
                compat(json!({"sanitizer": "moonshot"})),
            ))
        }
        _ => {
            let route = chat_route(
                "moonshot-chat",
                "moonshotai",
                "moonshot",
                Some("https://api.moonshot.ai/v1"),
                Arc::new(wrappers::MoonshotChat),
            );
            Ok(with_compat(
                model(d.apply(route).base_url(base).auth(auth), model_id)?,
                compat(
                    json!({"maxTokensField": "max_tokens", "supportsStrictMode": false, "supportsPromptCacheKey": true, "sanitizer": "moonshot", "reasoningField": "reasoning_content"}),
                ),
            ))
        }
    }
}

pub(super) fn minimax(model_id: &str, s: &mut Settings, name: &str) -> Result<LanguageModel> {
    let api_key = s.string("apiKey");
    let base = s.string("baseURL");
    let mut d = Defaults::from(s);
    d.provider_options = std::mem::take(&mut s.rest);
    let auth = bearer(api_key, &["MINIMAX_API_KEY"]);
    match name {
        "minimax/chat" => {
            let route = chat_route(
                "minimax-chat",
                "minimax",
                "minimax",
                Some("https://api.minimax.io/v1"),
                Arc::new(wrappers::MinimaxChat),
            );
            Ok(with_compat(
                model(d.apply(route).base_url(base).auth(auth), model_id)?,
                compat(json!({"supportsStrictMode": false})),
            ))
        }
        "minimax/responses" => {
            let route = responses_route(
                "minimax-responses",
                "minimax",
                "minimax",
                Some("https://api.minimax.io/v1"),
                orp::protocol(),
            );
            model(d.apply(route).base_url(base).auth(auth), model_id)
        }
        _ => {
            let route = Route::new(
                "minimax-messages",
                am::protocol(),
                Endpoint::new(Some("https://api.minimax.io/anthropic/v1"), "/messages"),
                am::framing(),
            )
            .initial_provider("minimax", Some("minimax"))
            .headers_fn(anthropic_version());
            Ok(with_compat(
                model(d.apply(route).base_url(base).auth(auth), model_id)?,
                compat(json!({"requireSignature": false})),
            ))
        }
    }
}

pub(super) fn meta(model_id: &str, s: &mut Settings, name: &str) -> Result<LanguageModel> {
    let api_key = s.string("apiKey");
    let base = s
        .string("baseURL")
        .unwrap_or_else(|| "https://api.meta.ai/v1".into());
    let mut d = Defaults::from(s);
    d.provider_options = std::mem::take(&mut s.rest);
    let auth = bearer(api_key, &["META_API_KEY"]);
    match name {
        "meta/chat" => {
            let route = chat_route("meta-chat", "meta", "meta", None, oc::protocol());
            Ok(with_compat(
                model(d.apply(route).base_url(Some(base)).auth(auth), model_id)?,
                compat(
                    json!({"maxTokensField": "max_completion_tokens", "supportsPromptCacheKey": true}),
                ),
            ))
        }
        "meta/messages" => {
            let mut po = Object::new();
            po.insert(
                "thinking".into(),
                json!({"type": "adaptive", "display": "omitted"}),
            );
            let route = Route::new(
                "meta-messages",
                am::meta_protocol(),
                Endpoint::new(None, "/messages"),
                am::framing(),
            )
            .initial_provider("meta", Some("meta"))
            .with_provider_options(po);
            model(d.apply(route).base_url(Some(base)).auth(auth), model_id)
        }
        _ => {
            let route =
                responses_route("meta-responses", "meta", "meta", None, rv::meta_protocol())
                    .with_provider_options(orp::default_options());
            model(d.apply(route).base_url(Some(base)).auth(auth), model_id)
        }
    }
}

/// Alibaba's Model Studio host per region (`hosts`).
pub(crate) fn alibaba_host(region: &str) -> Option<&'static str> {
    match region {
        "ap-southeast-1" => Some("dashscope-intl.aliyuncs.com"),
        "cn-beijing" => Some("dashscope.aliyuncs.com"),
        "cn-hongkong" => Some("cn-hongkong.dashscope.aliyuncs.com"),
        "us-east-1" => Some("dashscope-us.aliyuncs.com"),
        _ => None,
    }
}

pub(super) fn alibaba(model_id: &str, s: &mut Settings, name: &str) -> Result<LanguageModel> {
    // upstream drops `body` for Alibaba settings
    let _ = s.take("body");
    let api_key = s.string("apiKey");
    let base = s.string("baseURL");
    let region = s.string("region");
    let workspace = s.string("workspaceID");
    let headers = s.headers();
    let host = match (&region, &workspace) {
        (None, _) => None,
        (Some(r), None) => alibaba_host(r).map(String::from),
        (Some(r), Some(w)) => Some(format!("{w}.{r}.maas.aliyuncs.com")),
    };
    if base.is_none() {
        let Some(r) = &region else {
            return Err(ProviderConfigurationError::new(
                "alibaba",
                "Alibaba requires region or baseURL",
            ));
        };
        if host.is_none() {
            return Err(ProviderConfigurationError::new(
                "alibaba",
                format!("Alibaba region {r} requires workspaceID or baseURL"),
            ));
        }
    }
    let d = Defaults {
        headers,
        body: None,
        provider_options: std::mem::take(&mut s.rest),
        generation: None,
    };
    let auth = bearer(api_key, &["DASHSCOPE_API_KEY", "ALIBABA_API_KEY"]);
    let host = host.unwrap_or_default();
    match name {
        "alibaba/messages" => {
            let route = Route::new(
                "alibaba-messages",
                am::alibaba_protocol(),
                Endpoint::new(None, "/messages"),
                Framing::Sse,
            )
            .initial_provider("alibaba", Some("alibaba"))
            .headers_fn(anthropic_version());
            let route = d
                .apply(route)
                .base_url(Some(
                    base.unwrap_or_else(|| format!("https://{host}/apps/anthropic/v1")),
                ))
                .auth(auth);
            Ok(with_compat(
                model(route, model_id)?,
                compat(json!({"requireSignature": false})),
            ))
        }
        "alibaba/responses" => {
            let route = Route::new(
                "alibaba-responses",
                rv::alibaba_protocol(),
                Endpoint::new(None, "/responses"),
                Framing::Sse,
            )
            .initial_provider("alibaba", Some("alibaba"));
            model(
                d.apply(route)
                    .base_url(Some(
                        base.unwrap_or_else(|| format!("https://{host}/compatible-mode/v1")),
                    ))
                    .auth(auth),
                model_id,
            )
        }
        _ => {
            let route = Route::new(
                "alibaba-chat",
                ocv::alibaba_protocol(),
                Endpoint::new(None, "/chat/completions"),
                Framing::Sse,
            )
            .initial_provider("alibaba", Some("alibaba"));
            let route = d
                .apply(route)
                .base_url(Some(
                    base.unwrap_or_else(|| format!("https://{host}/compatible-mode/v1")),
                ))
                .auth(auth);
            Ok(with_compat(
                model(route, model_id)?,
                ocv::alibaba_compatibility(),
            ))
        }
    }
}
