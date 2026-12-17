//! Image and decision entrypoints of the native provider packages (`providers/<P>/images.ts` →
//! `imageModel(modelID, settings)`, `providers/<P>/decisions.ts` → `decisionModel(modelID, settings)`).

use super::{PREFIX, Settings};
use crate::error::ProviderConfigurationError;
use crate::json::Object;
use crate::route::auth;
use crate::route::media::Deployment;
use crate::types::HttpOptions;
use serde_json::Value;

mod decision;
mod image;
mod image_platforms;
mod speech;
mod transcription;
mod video;

pub use decision::decision_model;
pub use image::image_model;
pub use speech::speech_model;
pub use transcription::transcription_model;
pub use video::video_model;

type Result<T> = std::result::Result<T, ProviderConfigurationError>;

/// The image entrypoints (`@opencode/ai/providers/<P>/images`).
pub fn is_image_package(package: &str) -> bool {
    package
        .strip_prefix(PREFIX)
        .is_some_and(|n| n.ends_with("/images"))
}

/// The decision entrypoints (`@opencode/ai/providers/<P>/decisions`).
pub fn is_decision_package(package: &str) -> bool {
    package
        .strip_prefix(PREFIX)
        .is_some_and(|n| n.ends_with("/decisions"))
}

/// The video entrypoints (`@opencode/ai/providers/<P>/videos`).
pub fn is_video_package(package: &str) -> bool {
    package
        .strip_prefix(PREFIX)
        .is_some_and(|n| n.ends_with("/videos"))
}

pub(super) fn options(s: Settings) -> Option<Object> {
    Some(s.options())
}

pub(super) fn http_body(body: Option<Object>) -> Option<HttpOptions> {
    body.map(|b| HttpOptions {
        body: Some(b),
        ..Default::default()
    })
}

pub(super) fn bearer(
    api_key: Option<String>,
    env: &[&str],
) -> std::sync::Arc<dyn crate::route::Auth> {
    auth::bearer_options(api_key, env)
}

/// `apiKey: false` (`AuthOptions.apiKey`): a provider that needs no key, so no env lookup and no auth header. The
/// resolver sets it for an enabled provider without a credential (`ModelResolver` `loadMedia`).
pub(super) fn key_disabled(s: &mut Settings) -> bool {
    if s.peek("apiKey") == Some(&Value::Bool(false)) {
        s.take("apiKey");
        return true;
    }
    false
}

/// `config({apiKey, baseURL, body, headers, ...providerOptions})` + `MediaRoute.deployment`.
pub(super) fn standard(s: &mut Settings, env: &[&str], default_base: Option<&str>) -> Deployment {
    let api_key = s.string("apiKey");
    let base = s.string("baseURL").or(default_base.map(String::from));
    let headers = s.headers();
    let body = s.body();
    Deployment::new(bearer(api_key, env), base, headers, body)
}

pub(super) fn take_rest(s: &mut Settings) -> Object {
    std::mem::replace(s, Settings::new(&Object::new())).options()
}
