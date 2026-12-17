//! Transcription entrypoints of the native provider packages (`providers/<P>/transcriptions.ts`).

use super::{Result, http_body, key_disabled, standard, take_rest};
use crate::json::Object;
use crate::providers::{PREFIX, Settings};
use crate::route::auth;
use crate::route::media::{MediaEndpoint, MediaPath};
use crate::transcription::{TranscriptionModel, TranscriptionProtocol};
use crate::types::HttpOptions;
use indexmap::IndexMap;

/// Build transcription models for the native provider transcription entrypoints.
pub fn transcription_model(
    package: &str,
    model_id: &str,
    settings: &Object,
) -> Option<Result<TranscriptionModel>> {
    let name = package.strip_prefix(PREFIX)?;
    let mut s = Settings::new(settings);
    Some(match name {
        "openai/transcriptions" => openai_transcription(
            "openai",
            model_id,
            &mut s,
            &["OPENAI_API_KEY"],
            "https://api.openai.com/v1",
        ),
        "openai-compatible/transcriptions" => openai_transcription(
            "openai-compatible",
            model_id,
            &mut s,
            &["OPENAI_API_KEY"],
            "https://api.openai.com/v1",
        ),
        "opencode/transcriptions" => openai_transcription(
            "opencode",
            model_id,
            &mut s,
            &["OPENCODE_API_KEY"],
            "https://opencode.ai/zen/v1",
        ),
        "deepgram/transcriptions" => deepgram_transcription(model_id, &mut s),
        "google/transcriptions" | "google-vertex/transcriptions" => google_transcription(
            if name == "google-vertex/transcriptions" {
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

fn openai_transcription(
    provider: &str,
    model_id: &str,
    s: &mut Settings,
    env: &[&str],
    default_base: &str,
) -> Result<TranscriptionModel> {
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
    Ok(TranscriptionModel {
        id: model_id.to_string(),
        provider: provider.to_string(),
        protocol: TranscriptionProtocol::OpenAI,
        endpoint: MediaEndpoint {
            base_url: deployment.base_url,
            path: MediaPath::Static("/audio/transcriptions".into()),
            query: IndexMap::new(),
        },
        auth: deployment.auth,
        http,
        provider_options: (!rest.is_empty()).then_some(rest),
    })
}

fn deepgram_transcription(model_id: &str, s: &mut Settings) -> Result<TranscriptionModel> {
    let keyless = key_disabled(s);
    let api_key = s.string("apiKey");
    let base = s
        .string("baseURL")
        .unwrap_or_else(|| "https://api.deepgram.com".into());
    let headers = s.headers();
    let body = s.body();
    let auth = if keyless {
        auth::none()
    } else {
        let credential = crate::route::auth::key_credential(api_key, &["DEEPGRAM_API_KEY"]);
        auth::scheme("Token", credential)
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
    Ok(TranscriptionModel {
        id: model_id.to_string(),
        provider: "deepgram".to_string(),
        protocol: TranscriptionProtocol::Deepgram,
        endpoint: MediaEndpoint {
            base_url: Some(base),
            path: MediaPath::Static("/v1/listen".into()),
            query: IndexMap::new(),
        },
        auth,
        http,
        provider_options: (!rest.is_empty()).then_some(rest),
    })
}

fn google_transcription(
    provider: &str,
    model_id: &str,
    s: &mut Settings,
) -> Result<TranscriptionModel> {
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
    Ok(TranscriptionModel {
        id: model_id.to_string(),
        provider: provider.to_string(),
        protocol: TranscriptionProtocol::Google,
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
