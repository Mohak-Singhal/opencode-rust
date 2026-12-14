//! Image entrypoints of the Google, Vertex, Meta, Alibaba and Cloudflare provider packages.

use super::{Result, bearer, standard, take_rest};
use crate::error::ProviderConfigurationError;
use crate::image::{self, ImageModel};
use crate::protocols::bedrock_converse as bc;
use crate::protocols::gemini;
use crate::providers::Settings;
use crate::route::auth::{self, Credential};
use crate::route::media::Deployment;

pub(super) fn google(model_id: &str, s: &mut Settings) -> Result<ImageModel> {
    let api_key = s.string("apiKey");
    let base = s.string("baseURL");
    let headers = s.headers();
    let body = s.body();
    let credential =
        crate::route::auth::key_credential(api_key, crate::providers::GOOGLE_API_KEY_ENV);
    let deployment = Deployment::new(
        auth::header("x-goog-api-key", credential),
        base,
        headers,
        body,
    );
    Ok(image::google::model(
        model_id,
        &deployment,
        Some(take_rest(s)),
    ))
}

pub(super) fn vertex(model_id: &str, s: &mut Settings) -> Result<ImageModel> {
    let access_token = s.string("accessToken");
    let api_key = s.string("apiKey");
    let base = s.string("baseURL");
    let body = s.body();
    let headers = s.headers();
    let location = s.string("location");
    let project = s.string("project");
    if api_key.is_some() && access_token.is_some() {
        return Err(ProviderConfigurationError::new(
            "google-vertex",
            "Google Vertex apiKey cannot be combined with accessToken or auth",
        ));
    }
    let key = gemini::vertex_api_key(
        api_key.as_deref(),
        access_token.as_deref(),
        false,
        project.as_deref(),
        location.as_deref(),
    )?;
    if key.is_some() && model_id.starts_with("endpoints/") {
        return Err(ProviderConfigurationError::new(
            "google-vertex",
            "Google Vertex tuned models do not support Express Mode API keys",
        ));
    }
    let location = gemini::vertex_location(location.as_deref());
    let project = gemini::vertex_project(project.as_deref());
    let base = gemini::vertex_gemini_base_url(
        base.as_deref(),
        key.is_some(),
        &location,
        project.clone(),
        model_id,
    )?;
    let auth = match key {
        Some(k) => auth::header("x-goog-api-key", Credential::value(k)),
        None => gemini::vertex_oauth(access_token.as_deref(), project),
    };
    let deployment = Deployment::new(auth, Some(base), headers, body);
    Ok(image::google::model(
        model_id,
        &deployment,
        Some(take_rest(s)),
    ))
}

pub(super) fn meta(model_id: &str, s: &mut Settings) -> Result<ImageModel> {
    // Meta's image factory takes no provider options.
    let deployment = standard(s, &["META_API_KEY"], None);
    Ok(image::meta::model(model_id, &deployment, None))
}

pub(super) fn alibaba(model_id: &str, s: &mut Settings) -> Result<ImageModel> {
    let body = s.body();
    let api_key = s.string("apiKey");
    let base = s.string("baseURL");
    let headers = s.headers();
    let region = s.string("region");
    let workspace = s.string("workspaceID");
    let host = match (&region, &workspace) {
        (None, _) => None,
        (Some(r), None) => crate::providers::alibaba_host(r).map(String::from),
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
    let base = base.unwrap_or_else(|| format!("https://{}/api/v1", host.unwrap_or_default()));
    let deployment = Deployment::new(
        bearer(api_key, &["DASHSCOPE_API_KEY", "ALIBABA_API_KEY"]),
        Some(base),
        headers,
        body,
    );
    Ok(image::alibaba::model(
        model_id,
        &deployment,
        Some(take_rest(s)),
    ))
}

/// `CloudflareWorkersAI.baseURL` / `runBaseURL` (and the gateway's, which differs only in the provider id).
pub(super) fn cloudflare_run_base(
    base: Option<String>,
    account: Option<String>,
    provider: &str,
    label: &str,
) -> Result<String> {
    let base = match base.filter(|b| !b.is_empty()) {
        Some(b) => b,
        None => match account.filter(|a| !a.is_empty()) {
            Some(a) => format!(
                "https://api.cloudflare.com/client/v4/accounts/{}/ai/v1",
                bc::sigv4::encode_uri_component(&a)
            ),
            None => {
                return Err(ProviderConfigurationError::new(
                    provider,
                    format!("{label}.configure requires accountId unless baseURL is supplied"),
                ));
            }
        },
    };
    let url = base.trim_end_matches('/');
    if !url.ends_with("/ai/v1") {
        return Err(ProviderConfigurationError::new(
            provider,
            format!(
                "{label} needs accountId or a baseURL ending in /ai/v1 to derive the Run API base"
            ),
        ));
    }
    Ok(format!("{}/run", &url[..url.len() - "/v1".len()]))
}

pub(super) const WORKERS_ENV: &[&str] = &[
    "CLOUDFLARE_API_KEY",
    "CLOUDFLARE_WORKERS_AI_TOKEN",
    "CLOUDFLARE_API_TOKEN",
];

pub(super) fn cloudflare_workers(model_id: &str, s: &mut Settings) -> Result<ImageModel> {
    let account = s.string("accountId");
    let api_key = s.string("apiKey");
    let base = s.string("baseURL");
    let body = s.body();
    let headers = s.headers();
    let run = cloudflare_run_base(
        base,
        account,
        "cloudflare-workers-ai",
        "CloudflareWorkersAI",
    )?;
    let deployment = Deployment::new(bearer(api_key, WORKERS_ENV), Some(run), headers, body);
    Ok(image::cloudflare::model(
        model_id,
        &deployment,
        Some(take_rest(s)),
    ))
}
