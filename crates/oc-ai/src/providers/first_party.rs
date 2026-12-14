//! Anthropic and OpenAI packages, including their `-compatible` variants.

use super::{Defaults, Result, Settings, bearer, compat, model, with_compat};
use crate::error::ProviderConfigurationError;
use crate::protocols::anthropic_messages as am;
use crate::protocols::open_responses as orp;
use crate::protocols::openai_chat as oc;
use crate::protocols::openai_responses as oai;
use crate::route::auth::Credential;
use crate::route::{Auth, LanguageModel, auth};
use indexmap::IndexMap;
use serde_json::json;
use std::sync::Arc;

fn anthropic_auth(
    provider: &str,
    api_key: Option<String>,
    auth_token: Option<String>,
    env: &[&str],
    label: &str,
) -> Result<Arc<dyn Auth>> {
    if api_key.is_some() && auth_token.is_some() {
        return Err(ProviderConfigurationError::new(
            provider,
            format!("{label} apiKey cannot be combined with authToken"),
        ));
    }
    if let Some(token) = auth_token {
        return Ok(auth::bearer(Credential::value(token)));
    }
    let credential = env
        .iter()
        .fold(Credential::optional(api_key, "apiKey"), |acc, e| {
            acc.or_else(Credential::env(e))
        });
    Ok(auth::header("x-api-key", credential))
}

pub(super) fn anthropic(model_id: &str, s: &mut Settings) -> Result<LanguageModel> {
    let api_key = s.string("apiKey");
    let auth_token = s.string("authToken");
    let base = s.string("baseURL");
    let auth = anthropic_auth(
        "anthropic",
        api_key,
        auth_token,
        &["ANTHROPIC_API_KEY"],
        "Anthropic",
    )?;
    let mut d = Defaults::from(s);
    d.provider_options = std::mem::take(&mut s.rest);
    let route = d
        .apply(am::route().provider("anthropic"))
        .base_url(Some(base.unwrap_or_else(|| am::DEFAULT_BASE_URL.into())))
        .auth(auth);
    model(route, model_id)
}

pub(super) fn anthropic_compatible(model_id: &str, s: &mut Settings) -> Result<LanguageModel> {
    let api_key = s.string("apiKey");
    let auth_token = s.string("authToken");
    let base = s.string("baseURL");
    let provider = s
        .string("provider")
        .unwrap_or_else(|| "anthropic-compatible".into());
    let auth = anthropic_auth(&provider, api_key, auth_token, &[], "Anthropic-compatible")?;
    let Some(base) = base.filter(|b| !b.is_empty()) else {
        return Err(ProviderConfigurationError::new(
            &provider,
            "Anthropic-compatible providers require a baseURL",
        ));
    };
    let mut d = Defaults::from(s);
    d.provider_options = std::mem::take(&mut s.rest);
    let base_route = if provider == "anthropic" {
        am::route()
    } else {
        am::route()
            .id("anthropic-compatible-messages")
            .provider("anthropic-compatible")
    };
    let route = d
        .apply(base_route.provider(&provider))
        .base_url(Some(base))
        .auth(auth);
    let mut m = model(route, model_id)?;
    m.provider = provider;
    Ok(m)
}

pub(super) fn openai(model_id: &str, s: &mut Settings, chat: bool) -> Result<LanguageModel> {
    let api_key = s.string("apiKey");
    let base = s.string("baseURL");
    let organization = s.string("organization");
    let project = s.string("project");
    let query = s.take("queryParams").and_then(|q| {
        q.as_object().map(|o| {
            o.iter()
                .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
                .collect::<IndexMap<_, _>>()
        })
    });
    let mut d = Defaults::from(s);
    let mut headers = IndexMap::new();
    if let Some(o) = organization {
        headers.insert("OpenAI-Organization".to_string(), o);
    }
    if let Some(p) = project {
        headers.insert("OpenAI-Project".to_string(), p);
    }
    for (k, v) in d.headers.take().unwrap_or_default() {
        headers.insert(k, v);
    }
    d.headers = if headers.is_empty() {
        None
    } else {
        Some(headers)
    };
    d.provider_options = std::mem::take(&mut s.rest);
    let base_route = if chat { oc::route() } else { oai::route() };
    let mut route = base_route
        .base_url(base)
        .auth(bearer(api_key, &["OPENAI_API_KEY"]));
    if let Some(q) = query {
        route = route.query(q);
    }
    let route = d.apply_openai(route, model_id);
    let m = model(route, model_id)?;
    Ok(if chat {
        with_compat(m, compat(json!({"supportsPromptCacheKey": true})))
    } else {
        m
    })
}

pub(super) fn openai_compatible(
    model_id: &str,
    s: &mut Settings,
    responses: bool,
) -> Result<LanguageModel> {
    let api_key = s.string("apiKey");
    let base = s.string("baseURL");
    let provider = s
        .string("provider")
        .unwrap_or_else(|| "openai-compatible".into());
    let mut d = Defaults::from(s);
    d.provider_options = std::mem::take(&mut s.rest);
    let base_route = if responses {
        orp::compatible_route()
    } else {
        oc::compatible_route()
    };
    let route = d
        .apply(base_route.provider(&provider))
        .base_url(base)
        .auth(bearer(api_key, &[]));
    model(route, model_id)
}
