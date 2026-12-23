//! Decision entrypoints of the native provider packages.

use super::image_platforms::{WORKERS_ENV, cloudflare_run_base};
use super::{Result, bearer, http_body, key_disabled, take_rest};
use crate::decision::{
    DecisionModel, google as google_decisions, openai as openai_decisions, system_one,
};
use crate::error::ProviderConfigurationError;
use crate::json::Object;
use crate::protocols::{gemini, google_interactions as google_vertex_interactions};
use crate::providers::{PREFIX, Settings};
use crate::route::auth::{self, Credential};
use indexmap::IndexMap;
use serde_json::Value;

// ---------------------------------------------------------------------------------------------
// Decisions
// ---------------------------------------------------------------------------------------------

/// Build a decision model for a native `.../decisions` entrypoint (`None`: not a decision package).
pub fn decision_model(
    package: &str,
    model_id: &str,
    settings: &Object,
) -> Option<Result<DecisionModel>> {
    let name = package.strip_prefix(PREFIX)?;
    let mut s = Settings::new(settings);
    Some(match name {
        "vercel-ai-gateway/decisions" => vercel_decision(model_id, &mut s),
        "typesafe-ai/decisions" => typesafe_like(
            model_id,
            &mut s,
            "typesafe-ai",
            "typesafe",
            "https://api.typesafe.ai/v1",
            "TYPESAFE_API_KEY",
        ),
        "opencode/decisions" => typesafe_like(
            model_id,
            &mut s,
            "opencode",
            "opencode",
            "https://opencode.ai/inference/systemone/v1",
            "OPENCODE_API_KEY",
        ),
        "google/decisions" => google_decision(model_id, &mut s),
        "azure/decisions" => azure_decision(model_id, &mut s),
        "google-vertex/decisions" => google_vertex_decision(model_id, &mut s),
        "openrouter/decisions" => openrouter_decision(model_id, &mut s),
        "digitalocean/decisions" => digitalocean_decision(model_id, &mut s),
        "baseten/decisions" => baseten_decision(model_id, &mut s),
        "cloudflare-workers-ai/decisions" => cloudflare_workers_decision(model_id, &mut s),
        "cloudflare-ai-gateway/decisions" => cloudflare_gateway_decision(model_id, &mut s),
        "openai/decisions" => openai_decision(model_id, &mut s),
        "openai-compatible/decisions" => openai_compatible_decision(model_id, &mut s),
        _ => return None,
    })
}

/// Azure's `OpenAIDecisions.api.with(openai)` entrypoint. It shares Azure OpenAI resource, proxy,
/// deployment URL, query, and API-key behavior with the language model package.
fn azure_decision(model_id: &str, s: &mut Settings) -> Result<DecisionModel> {
    let disabled_key = s.peek("apiKey") == Some(&Value::Bool(false));
    if disabled_key {
        s.take("apiKey");
    }
    let api_key = if disabled_key {
        None
    } else {
        s.string("apiKey")
    };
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
    let headers = s.headers();
    let body = s.body();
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
        (format!("{root}/deployments/{model_id}"), Some(query))
    } else if base.is_some() && custom_host {
        (root, query_params)
    } else {
        (format!("{root}/v1"), Some(query))
    };
    let credential =
        Credential::optional(api_key, "apiKey").or_else(Credential::env("AZURE_OPENAI_API_KEY"));
    let route = openai_decisions::route()
        .with_provider("azure", None)
        .with_base_url(Some(endpoint_base))
        .with_auth(if disabled_key {
            auth::none()
        } else {
            auth::and_then(
                auth::remove("authorization"),
                auth::header("api-key", credential),
            )
        })
        .with_headers(headers)
        .with_http(Some(crate::types::HttpOptions {
            body,
            query: endpoint_query,
            ..Default::default()
        }));
    Ok(route.model(model_id, None, Some(take_rest(s))))
}

/// Vertex's `GoogleDecisions.api.with({baseURL: interactions, auth})` entrypoint.
fn google_vertex_decision(model_id: &str, s: &mut Settings) -> Result<DecisionModel> {
    let disabled_key = s.peek("apiKey") == Some(&Value::Bool(false));
    if disabled_key {
        s.take("apiKey");
    }
    let api_key = if disabled_key {
        None
    } else {
        s.string("apiKey")
    };
    let access_token = s.string("accessToken");
    let base = s.string("baseURL");
    let location_input = s.string("location");
    let project_input = s.string("project");
    let headers = s.headers();
    let body = s.body();
    let api_key = if disabled_key {
        None
    } else {
        gemini::vertex_api_key(
            api_key.as_deref(),
            access_token.as_deref(),
            false,
            project_input.as_deref(),
            location_input.as_deref(),
        )?
    };
    let location = gemini::vertex_location(location_input.as_deref());
    let project = gemini::vertex_project(project_input.as_deref());
    let base = match base {
        Some(base) => base,
        None => google_vertex_interactions::vertex_base_url(
            &location,
            project.clone(),
            api_key.is_some(),
        )?,
    };
    let credential = match api_key {
        Some(key) => auth::header("x-goog-api-key", Credential::value(key)),
        None if disabled_key && access_token.is_none() => auth::none(),
        None => gemini::vertex_oauth(access_token.as_deref(), project),
    };
    let route = google_decisions::route()
        .with_provider("google-vertex", Some("vertex"))
        .with_base_url(Some(base))
        .with_auth(credential)
        .with_headers(headers)
        .with_http(http_body(body));
    Ok(route.model(model_id, None, Some(take_rest(s))))
}

/// `openai` decisions (`OpenAIDecisions.api.with({query: queryParams})`): `organization`/`project`
/// become OpenAI's headers, ahead of caller headers, and `queryParams` rides on every request.
fn openai_decision(model_id: &str, s: &mut Settings) -> Result<DecisionModel> {
    let api_key = s.string("apiKey");
    let base = s
        .string("baseURL")
        .unwrap_or_else(|| "https://api.openai.com/v1".into());
    let organization = s.string("organization");
    let project = s.string("project");
    let given = s.headers();
    let body = s.body();
    let query = s.take("queryParams").and_then(|q| {
        q.as_object().map(|o| {
            o.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect::<IndexMap<String, String>>()
        })
    });
    let mut headers = IndexMap::new();
    if let Some(o) = organization {
        headers.insert("OpenAI-Organization".to_string(), o);
    }
    if let Some(p) = project {
        headers.insert("OpenAI-Project".to_string(), p);
    }
    for (k, v) in given.unwrap_or_default() {
        headers.insert(k, v);
    }
    let headers = if headers.is_empty() {
        None
    } else {
        Some(headers)
    };
    let http = crate::types::HttpOptions {
        body,
        query,
        ..Default::default()
    };
    let route = openai_decisions::route()
        .with_provider("openai", None)
        .with_base_url(Some(base))
        .with_auth(bearer(api_key, &["OPENAI_API_KEY"]))
        .with_headers(headers)
        .with_http(Some(http));
    Ok(route.model(model_id, None, Some(take_rest(s))))
}

fn vercel_decision(model_id: &str, s: &mut Settings) -> Result<DecisionModel> {
    let api_key = s.string("apiKey");
    let base = s
        .string("baseURL")
        .unwrap_or_else(|| "https://ai-gateway.vercel.sh/v1".into());
    let headers = s.headers();
    let body = s.body();
    let route = openai_decisions::route()
        .with_provider("vercel-ai-gateway", None)
        .with_base_url(Some(base))
        .with_auth(bearer(
            api_key,
            &["AI_GATEWAY_API_KEY", "VERCEL_OIDC_TOKEN"],
        ))
        .with_headers(headers)
        .with_http(http_body(body));
    Ok(route.model(model_id, None, Some(take_rest(s))))
}

/// TypeSafe and OpenCode Zen: System One with TypeSafe's image opt-in header.
fn typesafe_like(
    model_id: &str,
    s: &mut Settings,
    provider: &str,
    key: &str,
    default_base: &str,
    env: &str,
) -> Result<DecisionModel> {
    let api_key = s.string("apiKey");
    let base = s.string("baseURL").unwrap_or_else(|| default_base.into());
    let headers = s.headers();
    let body = s.body();
    let mut merged = IndexMap::new();
    merged.insert(
        "TypeSafe-Danger-Zone-Images".to_string(),
        "true".to_string(),
    );
    for (k, v) in headers.unwrap_or_default() {
        merged.insert(k, v);
    }
    let route = system_one::route()
        .with_provider(provider, Some(key))
        .with_base_url(Some(base))
        .with_auth(bearer(api_key, &[env]))
        .with_headers(Some(merged))
        .with_http(http_body(body));
    Ok(route.model(model_id, None, Some(take_rest(s))))
}

/// `Google.configure(settings).decision(id)` (2.3.0): the media deployment's base URL, API key, headers and body.
fn google_decision(model_id: &str, s: &mut Settings) -> Result<DecisionModel> {
    let api_key = s.string("apiKey");
    let base = s.string("baseURL");
    let headers = s.headers();
    let body = s.body();
    let credential =
        crate::route::auth::key_credential(api_key, crate::providers::GOOGLE_API_KEY_ENV);
    let route = google_decisions::route()
        .with_base_url(base)
        .with_auth(auth::header("x-goog-api-key", credential))
        .with_headers(headers)
        .with_http(http_body(body));
    Ok(route.model(model_id, None, Some(take_rest(s))))
}

fn openrouter_decision(model_id: &str, s: &mut Settings) -> Result<DecisionModel> {
    let api_key = s.string("apiKey");
    let base = s
        .string("baseURL")
        .unwrap_or_else(|| "https://openrouter.ai/api/v1".into());
    let headers = s.headers();
    let body = s.body();
    let route = system_one::route()
        .with_provider("openrouter", Some("openrouter"))
        .with_base_url(Some(base))
        .with_auth(bearer(api_key, &["OPENROUTER_API_KEY"]))
        .with_headers(headers)
        .with_http(http_body(body));
    Ok(route.model(model_id, Some("state"), Some(take_rest(s))))
}

fn digitalocean_decision(model_id: &str, s: &mut Settings) -> Result<DecisionModel> {
    let api_key = s.string("apiKey");
    let base = s
        .string("baseURL")
        .unwrap_or_else(|| "https://inference.do-ai.run/v1".into());
    let headers = s.headers();
    let body = s.body();
    let mut merged = IndexMap::new();
    // DigitalOcean serves TypeSafe's Jev, which needs this header for images.
    merged.insert(
        "TypeSafe-Danger-Zone-Images".to_string(),
        "true".to_string(),
    );
    for (k, v) in headers.unwrap_or_default() {
        merged.insert(k, v);
    }
    let route = system_one::route()
        .with_provider("digitalocean", Some("digitalocean"))
        .with_base_url(Some(base))
        .with_auth(bearer(
            api_key,
            &[
                "DIGITALOCEAN_ACCESS_TOKEN",
                "DIGITALOCEAN_API_KEY",
                "DO_INFERENCE_API_KEY",
            ],
        ))
        .with_headers(Some(merged))
        // `config` always sets `http: {body}`.
        .with_http(http_body(body));
    Ok(route.model(model_id, None, Some(take_rest(s))))
}

/// `OpenAICompatible.decisionModel`: System One at the configured base URL. Compatible hosts follow llama.cpp's
/// System One API, which takes inline media in root `images` (alias of `files`).
fn openai_compatible_decision(model_id: &str, s: &mut Settings) -> Result<DecisionModel> {
    let keyless = key_disabled(s);
    let api_key = s.string("apiKey");
    let base = s.string("baseURL");
    let headers = s.headers();
    let body = s.body();
    let provider = s
        .string("provider")
        .unwrap_or_else(|| "openai-compatible".into());
    let route = system_one::route()
        .with_provider(&provider, None)
        .with_base_url(base)
        .with_auth(if keyless {
            auth::none()
        } else {
            bearer(api_key, &[])
        })
        .with_headers(headers)
        .with_http(http_body(body));
    Ok(route.model(model_id, Some("root"), Some(take_rest(s))))
}

fn baseten_decision(model_id: &str, s: &mut Settings) -> Result<DecisionModel> {
    let api_key = s.string("apiKey");
    let base = s
        .string("baseURL")
        .unwrap_or_else(|| "https://inference.baseten.co/v1".into());
    let headers = s.headers();
    let body = s.body();
    let route = system_one::baseten_route(&base)
        .with_auth(bearer(api_key, &["BASETEN_API_KEY"]))
        .with_headers(headers)
        .with_http(http_body(body));
    Ok(route.model(model_id, None, Some(take_rest(s))))
}

fn cloudflare_workers_decision(model_id: &str, s: &mut Settings) -> Result<DecisionModel> {
    let account = s.string("accountId");
    let api_key = s.string("apiKey");
    let base = s.string("baseURL");
    let headers = s.headers();
    let body = s.body();
    let run = cloudflare_run_base(
        base,
        account,
        "cloudflare-workers-ai",
        "CloudflareWorkersAI",
    )?;
    let route = system_one::cloudflare_route()
        .with_provider("cloudflare-workers-ai", None)
        .with_base_url(Some(run))
        .with_auth(bearer(api_key, WORKERS_ENV))
        .with_headers(headers)
        .with_http(http_body(body));
    Ok(route.model(model_id, None, Some(take_rest(s))))
}

fn cloudflare_gateway_decision(model_id: &str, s: &mut Settings) -> Result<DecisionModel> {
    let account = s.string("accountId");
    let api_key = s.string("apiKey");
    let base = s.string("baseURL");
    let cache_key = s.string("cacheKey");
    let cache_ttl = s.take("cacheTtl");
    let collect_log = s.take("collectLog");
    let gateway_key = s.string("gatewayApiKey");
    let gateway_id = s.string("gatewayId");
    let user_headers = s.headers();
    let metadata = s.take("metadata");
    let skip_cache = s.take("skipCache");
    let body = s.body();
    let provider = "cloudflare-ai-gateway";
    let gid = gateway_id
        .map(|g| g.trim().to_string())
        .filter(|g| !g.is_empty())
        .unwrap_or_else(|| "default".into());
    let mut headers = IndexMap::new();
    headers.insert("cf-aig-gateway-id".to_string(), gid);
    if let Some(m) = metadata {
        headers.insert("cf-aig-metadata".to_string(), crate::json::encode(&m));
    }
    if let Some(t) = cache_ttl {
        headers.insert("cf-aig-cache-ttl".to_string(), crate::json::js_string(&t));
    }
    if let Some(k) = cache_key {
        headers.insert("cf-aig-cache-key".to_string(), k);
    }
    if let Some(v) = skip_cache {
        headers.insert("cf-aig-skip-cache".to_string(), crate::json::js_string(&v));
    }
    if let Some(v) = collect_log {
        headers.insert("cf-aig-collect-log".to_string(), crate::json::js_string(&v));
    }
    for (k, v) in user_headers.unwrap_or_default() {
        headers.insert(k, v);
    }
    let credential = Credential::optional(gateway_key.or(api_key), "apiKey")
        .or_else(Credential::env("CLOUDFLARE_API_TOKEN"))
        .or_else(Credential::env("CF_AIG_TOKEN"));
    let run = cloudflare_run_base(base, account, provider, "CloudflareAIGateway")?;
    let route = system_one::cloudflare_route()
        .with_provider(provider, None)
        .with_base_url(Some(run))
        .with_auth(auth::bearer(credential))
        .with_headers(Some(headers))
        .with_http(http_body(body));
    Ok(route.model(model_id, None, Some(take_rest(s))))
}
