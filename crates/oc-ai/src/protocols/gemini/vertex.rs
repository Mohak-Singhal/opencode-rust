//! Vertex AI helpers (`google-vertex-shared.ts`): project, location, host, auth and the Vertex route.

use super::{adc, vertex_protocol};
use crate::error::ProviderConfigurationError;
use crate::route::framing::Framing;
use crate::route::{Endpoint, Headers, Route};
use std::sync::Arc;

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

pub fn vertex_project(value: Option<&str>) -> Option<String> {
    value
        .map(String::from)
        .or_else(|| env("GOOGLE_VERTEX_PROJECT"))
        .or_else(|| env("GOOGLE_CLOUD_PROJECT"))
        .or_else(|| env("GCP_PROJECT"))
        .or_else(|| env("GCLOUD_PROJECT"))
}

pub fn vertex_location(value: Option<&str>) -> String {
    value
        .map(String::from)
        .or_else(|| env("GOOGLE_VERTEX_LOCATION"))
        .or_else(|| env("GOOGLE_CLOUD_LOCATION"))
        .or_else(|| env("VERTEX_LOCATION"))
        .unwrap_or_else(|| "global".into())
}

pub fn vertex_host(location: &str) -> String {
    match location {
        "global" => "aiplatform.googleapis.com".into(),
        "eu" | "us" => format!("aiplatform.{location}.rep.googleapis.com"),
        other => format!("{other}-aiplatform.googleapis.com"),
    }
}

pub fn require_project(value: Option<String>) -> Result<String, ProviderConfigurationError> {
    value.ok_or_else(|| {
        ProviderConfigurationError::new(
            "google-vertex",
            "Google Vertex requires a project when baseURL is not configured",
        )
    })
}

/// Express-mode API key resolution.
pub fn vertex_api_key(
    api_key: Option<&str>,
    access_token: Option<&str>,
    has_auth: bool,
    project: Option<&str>,
    location: Option<&str>,
) -> Result<Option<String>, ProviderConfigurationError> {
    if api_key.is_some() && (access_token.is_some() || has_auth) {
        return Err(ProviderConfigurationError::new(
            "google-vertex",
            "Google Vertex apiKey cannot be combined with accessToken or auth",
        ));
    }
    if access_token.is_some() || has_auth {
        return Ok(None);
    }
    if let Some(k) = api_key {
        return Ok(Some(k.into()));
    }
    if project.is_some() || location.is_some() {
        return Ok(None);
    }
    Ok(std::env::var("GOOGLE_VERTEX_API_KEY").ok())
}

/// Vertex OAuth auth: access token bearer, else Google ADC.
pub fn vertex_oauth(
    access_token: Option<&str>,
    project: Option<String>,
) -> Arc<dyn crate::route::Auth> {
    match access_token {
        Some(t) => crate::route::auth::bearer(crate::route::Credential::value(t)),
        None => adc::google_adc_auth(project),
    }
}

/// `google-vertex-gemini` route.
pub fn vertex_route() -> Route {
    Route::new(
        "google-vertex-gemini",
        vertex_protocol(),
        Endpoint::dynamic(None, |request, _| {
            let model = &request.model.id;
            let path = if model.starts_with("endpoints/") {
                model.clone()
            } else {
                format!("models/{model}")
            };
            format!("/{path}:streamGenerateContent?alt=sse")
        }),
        Framing::Sse,
    )
    .initial_provider("google-vertex", Some("vertex"))
    .continuation()
    .headers_fn(|request| {
        let mut h = Headers::new();
        if let Some(tier) = request.po_str("serviceTier") {
            h.insert("x-vertex-ai-llm-shared-request-type".into(), tier.into());
        }
        h
    })
}

/// Vertex Gemini base URL rules.
pub fn vertex_gemini_base_url(
    base_url: Option<&str>,
    api_key: bool,
    location: &str,
    project: Option<String>,
    model_id: &str,
) -> Result<String, ProviderConfigurationError> {
    if let Some(b) = base_url {
        return Ok(b.into());
    }
    if api_key {
        return Ok("https://aiplatform.googleapis.com/v1/publishers/google".into());
    }
    let endpoint_model = model_id.starts_with("endpoints/");
    Ok(format!(
        "https://{}/v1beta1/projects/{}/locations/{location}{}",
        vertex_host(location),
        require_project(project)?,
        if endpoint_model {
            ""
        } else {
            "/publishers/google"
        }
    ))
}
