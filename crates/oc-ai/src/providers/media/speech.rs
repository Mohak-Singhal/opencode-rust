//! Speech entrypoints of the native provider packages (`providers/<P>/speech.ts`).

use super::{Result, http_body, key_disabled, standard, take_rest};
use crate::json::Object;
use crate::providers::{PREFIX, Settings};
use crate::route::auth;
use crate::route::media::{MediaEndpoint, MediaPath};
use crate::speech::{SpeechModel, SpeechProtocol};
use crate::types::HttpOptions;
use indexmap::IndexMap;

/// Build speech models for the native provider speech entrypoints.
pub fn speech_model(
    package: &str,
    model_id: &str,
    settings: &Object,
) -> Option<Result<SpeechModel>> {
    let name = package.strip_prefix(PREFIX)?;
    let mut s = Settings::new(settings);
    Some(match name {
        "openai/speech" => openai_speech(
            "openai",
            model_id,
            &mut s,
            &["OPENAI_API_KEY"],
            "https://api.openai.com/v1",
        ),
        "openai-compatible/speech" => openai_speech(
            "openai-compatible",
            model_id,
            &mut s,
            &["OPENAI_API_KEY"],
            "https://api.openai.com/v1",
        ),
        "opencode/speech" => openai_speech(
            "opencode",
            model_id,
            &mut s,
            &["OPENCODE_API_KEY"],
            "https://opencode.ai/zen/v1",
        ),
        "xai/speech" => xai_speech(model_id, &mut s),
        "google/speech" | "google-vertex/speech" => google_speech(
            if name == "google-vertex/speech" {
                "google-vertex"
            } else {
                "google"
            },
            model_id,
            &mut s,
        ),
        _ => return None,
    })
}

fn openai_speech(
    provider: &str,
    model_id: &str,
    s: &mut Settings,
    env: &[&str],
    default_base: &str,
) -> Result<SpeechModel> {
    let keyless = key_disabled(s);
    let deployment = if keyless {
        crate::route::media::Deployment::new(
            auth::none(),
            s.string("baseURL").or_else(|| Some(default_base.into())),
            s.headers(),
            s.body(),
        )
    } else {
        standard(s, env, Some(default_base))
    };
    let http = HttpOptions::merge(
        &[
            deployment.headers.map(|headers| HttpOptions {
                headers: Some(headers),
                ..Default::default()
            }),
            deployment.http,
        ]
        .iter()
        .map(Option::as_ref)
        .collect::<Vec<_>>(),
    );
    let rest = take_rest(s);
    Ok(SpeechModel {
        id: model_id.to_string(),
        provider: provider.to_string(),
        protocol: SpeechProtocol::OpenAI,
        endpoint: MediaEndpoint {
            base_url: deployment.base_url,
            path: MediaPath::Static("/audio/speech".into()),
            query: IndexMap::new(),
        },
        auth: deployment.auth,
        http,
        provider_options: (!rest.is_empty()).then_some(rest),
    })
}

fn xai_speech(model_id: &str, s: &mut Settings) -> Result<SpeechModel> {
    let keyless = key_disabled(s);
    let deployment = if keyless {
        crate::route::media::Deployment::new(
            auth::none(),
            s.string("baseURL")
                .or_else(|| Some("https://api.x.ai/v1".into())),
            s.headers(),
            s.body(),
        )
    } else {
        standard(s, &["XAI_API_KEY"], Some("https://api.x.ai/v1"))
    };
    let http = HttpOptions::merge(
        &[
            deployment.headers.map(|headers| HttpOptions {
                headers: Some(headers),
                ..Default::default()
            }),
            deployment.http,
        ]
        .iter()
        .map(Option::as_ref)
        .collect::<Vec<_>>(),
    );
    let rest = take_rest(s);
    Ok(SpeechModel {
        id: model_id.to_string(),
        provider: "xai".to_string(),
        protocol: SpeechProtocol::Xai,
        endpoint: MediaEndpoint {
            base_url: deployment.base_url,
            path: MediaPath::Static("/tts".into()),
            query: IndexMap::new(),
        },
        auth: deployment.auth,
        http,
        provider_options: (!rest.is_empty()).then_some(rest),
    })
}

fn google_speech(provider: &str, model_id: &str, s: &mut Settings) -> Result<SpeechModel> {
    let keyless = key_disabled(s);
    let api_key = s.string("apiKey");
    let base = s
        .string("baseURL")
        .unwrap_or_else(|| "https://generativelanguage.googleapis.com/v1beta".into());
    let headers = s.headers();
    let body = s.body();
    let auth = if keyless {
        auth::none()
    } else {
        let credential =
            crate::route::auth::key_credential(api_key, crate::providers::GOOGLE_API_KEY_ENV);
        auth::header("x-goog-api-key", credential)
    };
    let http = HttpOptions::merge(
        &[
            headers.map(|headers| HttpOptions {
                headers: Some(headers),
                ..Default::default()
            }),
            http_body(body),
        ]
        .iter()
        .map(Option::as_ref)
        .collect::<Vec<_>>(),
    );
    let rest = take_rest(s);
    Ok(SpeechModel {
        id: model_id.to_string(),
        provider: provider.to_string(),
        protocol: SpeechProtocol::Google,
        endpoint: MediaEndpoint {
            base_url: Some(base),
            path: MediaPath::Static(format!("/models/{model_id}:generateContent")),
            query: IndexMap::new(),
        },
        auth,
        http,
        provider_options: (!rest.is_empty()).then_some(rest),
    })
}
