//! Google packages: Gemini, Interactions and the Vertex AI (Gemini, Anthropic, OpenAPI, Mistral) routes.

use super::{Defaults, Result, Settings, chat_route, model, responses_route};
use crate::error::ProviderConfigurationError;
use crate::protocols::anthropic_messages as am;
use crate::protocols::google_interactions as gi;
use crate::protocols::open_responses as orp;
use crate::protocols::openai_chat as oc;
use crate::protocols::{gemini, mistral_chat};
use crate::route::auth::Credential;
use crate::route::framing::Framing;
use crate::route::{Endpoint, EndpointPath, LanguageModel, Route, auth};
use std::sync::Arc;

/// The Google provider's API-key environment variables, in lookup order (v2.4.6 `providers/google.ts:27`,
/// `fix(ai): read GEMINI_API_KEY for Google`, #68544). Every Google API shares the provider's auth.
pub const GOOGLE_API_KEY_ENV: &[&str] = &[
    "GOOGLE_GENERATIVE_AI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
];

pub(super) fn google(
    model_id: &str,
    s: &mut Settings,
    interactions: bool,
) -> Result<LanguageModel> {
    let api_key = s.string("apiKey");
    let base = s.string("baseURL");
    let mut d = Defaults::from(s);
    d.provider_options = std::mem::take(&mut s.rest);
    let credential = crate::route::auth::key_credential(api_key, GOOGLE_API_KEY_ENV);
    let base_route = if interactions {
        gi::route()
    } else {
        gemini::route()
    };
    let route = d
        .apply(base_route)
        .base_url(base)
        .auth(auth::header("x-goog-api-key", credential));
    model(route, model_id)
}

struct VertexInput {
    access_token: Option<String>,
    api_key: Option<String>,
    base: Option<String>,
    location: Option<String>,
    project: Option<String>,
}

fn vertex_input(s: &mut Settings) -> VertexInput {
    VertexInput {
        access_token: s.string("accessToken"),
        api_key: s.string("apiKey"),
        base: s.string("baseURL"),
        location: s.string("location"),
        project: s.string("project"),
    }
}

pub(super) fn vertex_gemini(model_id: &str, s: &mut Settings) -> Result<LanguageModel> {
    let v = vertex_input(s);
    if v.api_key.is_some() && v.access_token.is_some() {
        return Err(ProviderConfigurationError::new(
            "google-vertex",
            "Google Vertex apiKey cannot be combined with accessToken or auth",
        ));
    }
    let mut d = Defaults::from(s);
    d.provider_options = std::mem::take(&mut s.rest);
    let api_key = gemini::vertex_api_key(
        v.api_key.as_deref(),
        v.access_token.as_deref(),
        false,
        v.project.as_deref(),
        v.location.as_deref(),
    )?;
    if api_key.is_some() && model_id.starts_with("endpoints/") {
        return Err(ProviderConfigurationError::new(
            "google-vertex",
            "Google Vertex tuned models do not support Express Mode API keys",
        ));
    }
    let location = gemini::vertex_location(v.location.as_deref());
    let project = gemini::vertex_project(v.project.as_deref());
    let base = gemini::vertex_gemini_base_url(
        v.base.as_deref(),
        api_key.is_some(),
        &location,
        project.clone(),
        model_id,
    )?;
    let auth = match api_key {
        Some(k) => auth::header("x-goog-api-key", Credential::value(k)),
        None => gemini::vertex_oauth(v.access_token.as_deref(), project),
    };
    model(
        d.apply(gemini::vertex_route())
            .base_url(Some(base))
            .auth(auth),
        model_id,
    )
}

pub(super) fn vertex_interactions(model_id: &str, s: &mut Settings) -> Result<LanguageModel> {
    let v = vertex_input(s);
    if v.api_key.is_some() && v.access_token.is_some() {
        return Err(ProviderConfigurationError::new(
            "google-vertex",
            "Google Vertex apiKey cannot be combined with accessToken or auth",
        ));
    }
    let mut d = Defaults::from(s);
    d.provider_options = std::mem::take(&mut s.rest);
    let api_key = gemini::vertex_api_key(
        v.api_key.as_deref(),
        v.access_token.as_deref(),
        false,
        v.project.as_deref(),
        v.location.as_deref(),
    )?;
    let location = gemini::vertex_location(v.location.as_deref());
    let project = gemini::vertex_project(v.project.as_deref());
    let base = match v.base {
        Some(b) => b,
        None => gi::vertex_base_url(&location, project.clone(), api_key.is_some())?,
    };
    let auth = match api_key {
        Some(k) => auth::header("x-goog-api-key", Credential::value(k)),
        None => gemini::vertex_oauth(v.access_token.as_deref(), project),
    };
    model(
        d.apply(gi::vertex_route()).base_url(Some(base)).auth(auth),
        model_id,
    )
}

pub(super) fn vertex_messages(model_id: &str, s: &mut Settings) -> Result<LanguageModel> {
    let v = vertex_input(s);
    if v.api_key.is_some() {
        return Err(ProviderConfigurationError::new(
            "google-vertex",
            "Google Vertex Messages does not support API keys",
        ));
    }
    let mut d = Defaults::from(s);
    d.provider_options = std::mem::take(&mut s.rest);
    let location = gemini::vertex_location(v.location.as_deref());
    let project = gemini::vertex_project(v.project.as_deref());
    let base = match v.base {
        Some(b) => b,
        None => format!(
            "https://{}/v1/projects/{}/locations/{location}/publishers/anthropic/models",
            gemini::vertex_host(&location),
            gemini::require_project(project.clone())?
        ),
    };
    let mut route = am::route()
        .id("google-vertex-messages")
        .initial_provider("google-vertex", Some("vertex"));
    route.protocol = am::vertex_protocol();
    route.endpoint.path = EndpointPath::Dynamic(Arc::new(|request, _| {
        format!("/{}:streamRawPredict", request.model.id)
    }));
    let route = route
        .base_url(Some(base))
        .auth(gemini::vertex_oauth(v.access_token.as_deref(), project));
    model(d.apply(route), model_id)
}

pub(super) fn vertex_openapi(
    model_id: &str,
    s: &mut Settings,
    responses: bool,
) -> Result<LanguageModel> {
    let v = vertex_input(s);
    if v.api_key.is_some() {
        let label = if responses { "Responses" } else { "Chat" };
        return Err(ProviderConfigurationError::new(
            "google-vertex",
            format!("Google Vertex {label} does not support API keys"),
        ));
    }
    let mut d = Defaults::from(s);
    d.provider_options = std::mem::take(&mut s.rest);
    let location = gemini::vertex_location(v.location.as_deref());
    let project = gemini::vertex_project(v.project.as_deref());
    let base = match v.base {
        Some(b) => b,
        None => format!(
            "https://aiplatform.googleapis.com/v1/projects/{}/locations/{location}/endpoints/openapi",
            gemini::require_project(project.clone())?
        ),
    };
    let auth = gemini::vertex_oauth(v.access_token.as_deref(), project);
    let route = if responses {
        responses_route(
            "google-vertex-responses",
            "google-vertex",
            "vertex",
            None,
            orp::protocol(),
        )
        .with_provider_options(orp::default_options())
    } else {
        chat_route(
            "google-vertex-chat",
            "google-vertex",
            "vertex",
            None,
            oc::protocol(),
        )
    };
    model(d.apply(route).base_url(Some(base)).auth(auth), model_id)
}

pub(super) fn vertex_mistral(model_id: &str, s: &mut Settings) -> Result<LanguageModel> {
    let v = vertex_input(s);
    if v.api_key.is_some() {
        return Err(ProviderConfigurationError::new(
            "google-vertex",
            "Google Vertex Mistral does not support API keys",
        ));
    }
    let mut d = Defaults::from(s);
    d.provider_options = std::mem::take(&mut s.rest);
    let location = gemini::vertex_location(v.location.as_deref());
    let project = gemini::vertex_project(v.project.as_deref());
    let base = match v.base {
        Some(b) => b,
        None => format!(
            "https://{}/v1/projects/{}/locations/{location}/publishers/mistralai/models",
            gemini::vertex_host(&location),
            gemini::require_project(project.clone())?
        ),
    };
    let route = Route::new(
        "google-vertex-mistral",
        mistral_chat::vertex_protocol(),
        Endpoint::dynamic(None, |request, _| {
            format!("/{}:streamRawPredict", request.model.id)
        }),
        Framing::SseWithDone,
    )
    .initial_provider("google-vertex", Some("vertex"));
    let route = route
        .base_url(Some(base))
        .auth(gemini::vertex_oauth(v.access_token.as_deref(), project));
    model(d.apply(route), model_id)
}
