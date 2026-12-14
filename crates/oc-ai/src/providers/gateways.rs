//! Gateway packages: Vercel AI Gateway and Cloudflare (AI Gateway, Workers AI).

use super::wrappers::{Gateway, GatewayApi};
use super::{Defaults, Result, Settings, bearer, chat_route, compat, model, with_compat};
use crate::error::ProviderConfigurationError;
use crate::protocols::Protocol;
use crate::protocols::anthropic_messages as am;
use crate::protocols::bedrock_converse as bc;
use crate::protocols::open_responses as orp;
use crate::protocols::openai_chat as oc;
use crate::protocols::openai_responses as oai;
use crate::route::auth::Credential;
use crate::route::framing::Framing;
use crate::route::{Endpoint, Headers, LanguageModel, Route, RouteDefaults, auth};
use crate::types::{Compatibility, HttpOptions};
use indexmap::IndexMap;
use serde_json::json;
use std::sync::Arc;

pub(super) fn vercel(model_id: &str, s: &mut Settings, name: &str) -> Result<LanguageModel> {
    let api_key = s.string("apiKey");
    let base = s
        .string("baseURL")
        .unwrap_or_else(|| "https://ai-gateway.vercel.sh/v1".into());
    let mut d = Defaults::from(s);
    d.provider_options = std::mem::take(&mut s.rest);
    let auth = bearer(api_key, &["AI_GATEWAY_API_KEY", "VERCEL_OIDC_TOKEN"]);
    let kind = match name {
        "vercel-ai-gateway/messages" => "messages",
        "vercel-ai-gateway/responses" => "responses",
        "vercel-ai-gateway/chat" => "chat",
        _ => {
            if model_id.starts_with("openai/gpt-") || model_id.starts_with("spacexai/grok-") {
                "responses"
            } else if model_id.starts_with("meta/muse-") {
                "chat"
            } else {
                "messages"
            }
        }
    };
    let affinity = |route: Route| {
        route.headers_fn(|request| {
            let mut h = Headers::new();
            if let Some(k) = request.prompt_cache_key.as_ref().filter(|k| !k.is_empty()) {
                h.insert("x-session-affinity".into(), k.clone());
            }
            h
        })
    };
    let (route, compatibility) = match kind {
        "messages" => {
            let protocol: Arc<dyn Protocol> = Arc::new(Gateway {
                id: "vercel-ai-gateway-messages",
                inner: am::protocol(),
                api: GatewayApi::Messages,
            });
            let mut headers = IndexMap::new();
            headers.insert("anthropic-version".to_string(), "2023-06-01".to_string());
            let route = Route::new(
                "vercel-ai-gateway-messages",
                protocol,
                Endpoint::new(None, "/messages"),
                am::framing(),
            )
            .initial_provider("vercel-ai-gateway", Some("vercel-ai-gateway"))
            .with_headers(headers);
            (
                route,
                compat(json!({"requireSignature": model_id.starts_with("anthropic/")})),
            )
        }
        "responses" => {
            let protocol: Arc<dyn Protocol> = Arc::new(Gateway {
                id: "vercel-ai-gateway-responses",
                inner: orp::protocol(),
                api: GatewayApi::Responses,
            });
            let route = Route::new(
                "vercel-ai-gateway-responses",
                protocol,
                Endpoint::new(None, orp::PATH),
                Framing::Sse,
            )
            .initial_provider("vercel-ai-gateway", Some("vercel-ai-gateway"))
            .with_provider_options(orp::default_options());
            (route, Compatibility::default())
        }
        _ => {
            let protocol: Arc<dyn Protocol> = Arc::new(Gateway {
                id: "vercel-ai-gateway-chat",
                inner: oc::protocol(),
                api: GatewayApi::Chat,
            });
            let route = Route::new(
                "vercel-ai-gateway-chat",
                protocol,
                Endpoint::new(None, "/chat/completions"),
                Framing::SseWithDone,
            )
            .initial_provider("vercel-ai-gateway", Some("vercel-ai-gateway"));
            (route, compat(json!({"reasoningField": "reasoning"})))
        }
    };
    let route = d.apply(affinity(route)).base_url(Some(base)).auth(auth);
    let m = model(route, model_id)?;
    Ok(if compatibility == Compatibility::default() {
        m
    } else {
        with_compat(m, compatibility)
    })
}

pub(super) fn cloudflare_gateway(model_id: &str, s: &mut Settings) -> Result<LanguageModel> {
    let account = s.string("accountId");
    let api_key = s.string("apiKey");
    let base = s.string("baseURL");
    let cache_key = s.string("cacheKey");
    let cache_ttl = s.take("cacheTtl");
    let collect_log = s.take("collectLog");
    let gateway_key = s.string("gatewayApiKey");
    let gateway_id = s.string("gatewayId");
    let metadata = s.take("metadata");
    let skip_cache = s.take("skipCache");
    let user_headers = s.headers();
    let body = s.body();
    let po = std::mem::take(&mut s.rest);
    let provider = "cloudflare-ai-gateway";
    let account_id = || -> Result<String> {
        account.clone().filter(|a| !a.is_empty()).ok_or_else(|| {
            ProviderConfigurationError::new(
                provider,
                "CloudflareAIGateway.configure requires accountId unless baseURL is supplied",
            )
        })
    };
    let gid = gateway_id
        .map(|g| g.trim().to_string())
        .filter(|g| !g.is_empty())
        .unwrap_or_else(|| "default".into());
    let mut cf_headers = IndexMap::new();
    if let Some(m) = metadata {
        cf_headers.insert("cf-aig-metadata".to_string(), crate::json::encode(&m));
    }
    if let Some(t) = cache_ttl {
        cf_headers.insert("cf-aig-cache-ttl".to_string(), crate::json::js_string(&t));
    }
    if let Some(k) = cache_key {
        cf_headers.insert("cf-aig-cache-key".to_string(), k);
    }
    if let Some(v) = skip_cache {
        cf_headers.insert("cf-aig-skip-cache".to_string(), crate::json::js_string(&v));
    }
    if let Some(v) = collect_log {
        cf_headers.insert("cf-aig-collect-log".to_string(), crate::json::js_string(&v));
    }
    for (k, v) in user_headers.unwrap_or_default() {
        cf_headers.insert(k, v);
    }
    let credential = Credential::optional(gateway_key.or(api_key), "apiKey")
        .or_else(Credential::env("CLOUDFLARE_API_TOKEN"))
        .or_else(Credential::env("CF_AIG_TOKEN"));
    let native = base.is_none();
    let rest_base = match &base {
        Some(b) => b.clone(),
        None => format!(
            "https://api.cloudflare.com/client/v4/accounts/{}/ai/v1",
            bc::sigv4::encode_uri_component(&account_id()?)
        ),
    };
    let mut rest_headers = IndexMap::new();
    rest_headers.insert("cf-aig-gateway-id".to_string(), gid.clone());
    for (k, v) in &cf_headers {
        rest_headers.insert(k.clone(), v.clone());
    }
    let rest_defaults = |route: Route, headers: IndexMap<String, String>| {
        route.defaults(RouteDefaults {
            headers: Some(headers),
            generation: None,
            provider_options: Some(po.clone()),
            http: body.clone().map(|b| HttpOptions {
                body: Some(b),
                ..Default::default()
            }),
        })
    };
    let passthrough = |route: Route, kind: &str| -> Result<Route> {
        if native {
            let url = format!(
                "https://gateway.ai.cloudflare.com/v1/{}/{}/{kind}",
                bc::sigv4::encode_uri_component(&account_id()?),
                bc::sigv4::encode_uri_component(&gid)
            );
            Ok(rest_defaults(route, cf_headers.clone())
                .base_url(Some(url))
                .auth(auth::bearer_header(
                    "cf-aig-authorization",
                    credential.clone(),
                )))
        } else {
            Ok(rest_defaults(route, rest_headers.clone())
                .base_url(Some(rest_base.clone()))
                .auth(auth::bearer(credential.clone())))
        }
    };
    if let Some(rest) = model_id.strip_prefix("openai/") {
        let route = passthrough(
            oai::route()
                .id("cloudflare-ai-gateway-responses")
                .provider(provider),
            "openai",
        )?;
        return model(route, if native { rest } else { model_id });
    }
    if let Some(rest) = model_id.strip_prefix("anthropic/") {
        let route = passthrough(
            am::route()
                .id("cloudflare-ai-gateway-messages")
                .provider(provider),
            "anthropic/v1",
        )?;
        let id = if native {
            rest.replace('.', "-")
        } else {
            model_id.to_string()
        };
        return model(route, &id);
    }
    let route = rest_defaults(
        oc::route()
            .id("cloudflare-ai-gateway-chat")
            .provider(provider),
        rest_headers.clone(),
    )
    .base_url(Some(rest_base))
    .auth(auth::bearer(credential));
    let id = model_id.strip_prefix("workers-ai/").unwrap_or(model_id);
    model(route, id)
}

pub(super) fn cloudflare_workers(model_id: &str, s: &mut Settings) -> Result<LanguageModel> {
    let account = s.string("accountId");
    let api_key = s.string("apiKey");
    let base = match s.string("baseURL") {
        Some(b) => b,
        None => match account.filter(|a| !a.is_empty()) {
            Some(a) => format!(
                "https://api.cloudflare.com/client/v4/accounts/{}/ai/v1",
                bc::sigv4::encode_uri_component(&a)
            ),
            None => {
                return Err(ProviderConfigurationError::new(
                    "cloudflare-workers-ai",
                    "CloudflareWorkersAI.configure requires accountId unless baseURL is supplied",
                ));
            }
        },
    };
    let mut d = Defaults::from(s);
    d.provider_options = std::mem::take(&mut s.rest);
    let route = chat_route(
        "cloudflare-workers-ai",
        "cloudflare-workers-ai",
        "cloudflare-workers-ai",
        None,
        oc::protocol(),
    );
    let route = d.apply(route).base_url(Some(base)).auth(bearer(
        api_key,
        &[
            "CLOUDFLARE_API_KEY",
            "CLOUDFLARE_WORKERS_AI_TOKEN",
            "CLOUDFLARE_API_TOKEN",
        ],
    ));
    model(route, model_id)
}
