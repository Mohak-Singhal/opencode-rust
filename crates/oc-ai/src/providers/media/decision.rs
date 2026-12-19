//! Decision entrypoints of the native provider packages.

use super::image_platforms::{WORKERS_ENV, cloudflare_run_base};
use super::{Result, bearer, http_body, key_disabled, take_rest};
use crate::decision::{
    DecisionModel, google as google_decisions, openai as openai_decisions, system_one,
};
use crate::json::Object;
use crate::providers::{PREFIX, Settings};
use crate::route::auth::{self, Credential};
use indexmap::IndexMap;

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
