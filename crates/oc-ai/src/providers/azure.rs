//! Azure OpenAI packages: Responses, Chat, Messages and the realtime channel options.

use super::{Defaults, Result, Settings, compat, model, with_compat};
use crate::error::ProviderConfigurationError;
use crate::protocols::anthropic_messages as am;
use crate::protocols::openai_chat as oc;
use crate::protocols::openai_responses as oai;
use crate::route::auth::Credential;
use crate::route::{LanguageModel, auth};
use indexmap::IndexMap;
use serde_json::json;

pub(super) fn azure(model_id: &str, s: &mut Settings, chat: bool) -> Result<LanguageModel> {
    let api_key = s.string("apiKey");
    let api_version = s.string("apiVersion");
    let base = s.string("baseURL");
    let resource = s.string("resourceName");
    let deployment_urls = s
        .take("useDeploymentBasedUrls")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let query_params: Option<IndexMap<String, String>> = s.take("queryParams").and_then(|q| {
        q.as_object().map(|o| {
            o.iter()
                .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
                .collect()
        })
    });
    if base.is_none() && resource.is_none() {
        return Err(ProviderConfigurationError::new(
            "azure",
            "Azure requires resourceName or baseURL",
        ));
    }
    let mut d = Defaults::from(s);
    d.provider_options = std::mem::take(&mut s.rest);
    let root = base
        .clone()
        .unwrap_or_else(|| {
            format!(
                "https://{}.openai.azure.com/openai",
                resource.clone().unwrap_or_default().trim()
            )
        })
        .trim_end_matches('/')
        .to_string();
    let mut query = IndexMap::new();
    query.insert(
        "api-version".to_string(),
        api_version.unwrap_or_else(|| "v1".into()),
    );
    for (k, v) in query_params.clone().unwrap_or_default() {
        query.insert(k, v);
    }
    let custom_host = base
        .as_ref()
        .and_then(|b| url::Url::parse(b).ok())
        .map(|u| !u.host_str().unwrap_or("").ends_with(".openai.azure.com"))
        .unwrap_or(false);
    let (endpoint_base, endpoint_query) = if deployment_urls {
        (format!("{root}/deployments/{model_id}"), query)
    } else if base.is_some() && custom_host {
        (root, query_params.unwrap_or_default())
    } else {
        (format!("{root}/v1"), query)
    };
    let credential =
        Credential::optional(api_key, "apiKey").or_else(Credential::env("AZURE_OPENAI_API_KEY"));
    let azure_auth = auth::and_then(
        auth::remove("authorization"),
        auth::header("api-key", credential),
    );
    let base_route = if chat {
        oc::route().id("azure-openai-chat").provider("azure")
    } else {
        oai::route()
            .id("azure-openai-responses")
            .provider("azure")
            .channel(Some(azure_channel()))
    };
    let route = base_route
        .base_url(Some(endpoint_base))
        .query(endpoint_query)
        .auth(azure_auth);
    let route = d.apply_openai(route, model_id);
    let m = model(route, model_id)?;
    Ok(if chat {
        with_compat(m, compat(json!({"supportsPromptCacheKey": true})))
    } else {
        m
    })
}

/// `azure/messages` (`Azure.messagesModel`): Claude on Foundry serves Anthropic Messages under the resource's
/// `services.ai.azure.com` host and accepts the resource key as `x-api-key`; it rejects `api-key`.
pub(super) fn azure_messages(model_id: &str, s: &mut Settings) -> Result<LanguageModel> {
    let api_key = s.string("apiKey");
    let _api_version = s.string("apiVersion");
    let base = s.string("baseURL");
    let resource = s.string("resourceName");
    let _deployment_urls = s.take("useDeploymentBasedUrls");
    let query_params: Option<IndexMap<String, String>> = s.take("queryParams").and_then(|q| {
        q.as_object().map(|o| {
            o.iter()
                .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
                .collect()
        })
    });
    if base.is_none() && resource.is_none() {
        return Err(ProviderConfigurationError::new(
            "azure",
            "Azure requires resourceName or baseURL",
        ));
    }
    let mut d = Defaults::from(s);
    d.provider_options = std::mem::take(&mut s.rest);
    let root = base
        .unwrap_or_else(|| {
            format!(
                "https://{}.services.ai.azure.com/anthropic/v1",
                resource.unwrap_or_default().trim()
            )
        })
        .trim_end_matches('/')
        .to_string();
    let credential =
        Credential::optional(api_key, "apiKey").or_else(Credential::env("AZURE_OPENAI_API_KEY"));
    let azure_auth = auth::and_then(
        auth::remove("authorization"),
        auth::header("x-api-key", credential),
    );
    let route = d
        .apply(am::route().id("azure-anthropic-messages").provider("azure"))
        .base_url(Some(root))
        .query(query_params.unwrap_or_default())
        .auth(azure_auth);
    model(route, model_id)
}

/// Azure's Responses WebSocket (`providers/azure.ts` `responsesRoute.transport`): only the v1 API of an
/// `*.openai.azure.com` resource offers it, at the same path without `api-version`.
fn azure_channel() -> crate::protocols::open_responses_channel::ChannelOptions {
    crate::protocols::open_responses_channel::ChannelOptions::new(
        "azure-openai-responses",
        "Azure OpenAI Responses",
        Some(55 * 60 * 1000),
    )
    .enabled(|value| {
        let Ok(url) = url::Url::parse(value) else {
            return false;
        };
        url.scheme() == "https"
            && url
                .host_str()
                .is_some_and(|h| h.ends_with(".openai.azure.com"))
            && url.path().ends_with("/openai/v1/responses")
            && url
                .query_pairs()
                .find(|(k, _)| k == "api-version")
                .map(|(_, v)| v.into_owned())
                .as_deref()
                == Some("v1")
    })
    .url(|value| {
        let Ok(mut url) = url::Url::parse(value) else {
            return value.to_string();
        };
        let pairs: Vec<(String, String)> = url
            .query_pairs()
            .filter(|(k, _)| k != "api-version")
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        if pairs.is_empty() {
            url.set_query(None);
        } else {
            let encoded: String = url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(pairs.iter())
                .finish();
            url.set_query(Some(&encoded));
        }
        url.to_string()
    })
}
