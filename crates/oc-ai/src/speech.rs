//! Speech synthesis. Models are protocol/deployment pairs; this first native route ports OpenAI's
//! `/audio/speech` endpoint while the route types allow additional provider protocols to be added.

use crate::error::AIError;
use crate::json::{Object, merge_records};
use crate::media::MediaAsset;
use crate::route::auth::{Auth, bearer_options};
use crate::route::media::{self, Identity, MediaBody, MediaEndpoint, MediaPath};
use crate::types::HttpOptions;
use futures::{Stream, StreamExt};
use indexmap::IndexMap;
use serde_json::json;
use std::pin::Pin;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct SpeechResponse {
    pub audio: MediaAsset,
    pub usage: Option<Object>,
    pub provider_metadata: Option<Object>,
}

#[derive(Debug, Clone)]
pub enum SpeechEvent {
    AudioDelta(Vec<u8>),
    Finish(Box<SpeechResponse>),
}

#[derive(Clone)]
pub struct SpeechRequest {
    pub model: SpeechModel,
    pub text: String,
    pub voice: Option<String>,
    pub format: Option<String>,
    pub speed: Option<f64>,
    pub instructions: Option<String>,
    pub provider_options: Option<Object>,
    pub http: Option<HttpOptions>,
}

#[derive(Clone)]
pub struct SpeechModel {
    pub id: String,
    pub provider: String,
    pub endpoint: MediaEndpoint<SpeechRequest>,
    pub auth: Arc<dyn Auth>,
    pub http: Option<HttpOptions>,
    pub provider_options: Option<Object>,
}

impl SpeechModel {
    pub fn openai(
        id: impl Into<String>,
        api_key: Option<String>,
        base_url: Option<String>,
        http: Option<HttpOptions>,
    ) -> Self {
        let endpoint = MediaEndpoint {
            base_url: Some(base_url.unwrap_or_else(|| "https://api.openai.com/v1".into())),
            path: MediaPath::Static("/audio/speech".into()),
            query: IndexMap::new(),
        };
        Self {
            id: id.into(),
            provider: "openai".into(),
            endpoint,
            auth: bearer_options(api_key, &["OPENAI_API_KEY"]),
            http,
            provider_options: None,
        }
    }
}

impl SpeechRequest {
    pub fn new(model: SpeechModel, text: impl Into<String>) -> Self {
        Self {
            model,
            text: text.into(),
            voice: None,
            format: None,
            speed: None,
            instructions: None,
            provider_options: None,
            http: None,
        }
    }
}

fn body(request: &SpeechRequest) -> MediaBody {
    let mut value = Object::new();
    value.insert("model".into(), json!(request.model.id));
    value.insert("input".into(), json!(request.text));
    if let Some(voice) = &request.voice {
        value.insert("voice".into(), json!(voice));
    }
    if let Some(format) = &request.format {
        value.insert("response_format".into(), json!(format));
    }
    if let Some(speed) = request.speed {
        value.insert("speed".into(), json!(speed));
    }
    if let Some(instructions) = &request.instructions {
        value.insert("instructions".into(), json!(instructions));
    }
    if let Some(options) = request.model.provider_options.as_ref() {
        for (key, option) in options {
            value.insert(key.clone(), option.clone());
        }
    }
    if let Some(options) = request.provider_options.as_ref() {
        for (key, option) in options {
            value.insert(key.clone(), option.clone());
        }
    }
    let http = http(request);
    let value = merge_records(&[
        Some(&value),
        http.as_ref().and_then(|options| options.body.as_ref()),
    ])
    .unwrap_or(value);
    MediaBody::json(value)
}

fn http(request: &SpeechRequest) -> Option<HttpOptions> {
    HttpOptions::merge(&[request.model.http.as_ref(), request.http.as_ref()])
}

pub async fn generate(
    client: &reqwest::Client,
    request: SpeechRequest,
) -> Result<SpeechResponse, AIError> {
    let body = body(&request);
    let options = http(&request);
    let response = media::submit(
        client,
        &request.model.endpoint,
        request.model.auth.as_ref(),
        options.as_ref(),
        &request,
        &body,
    )
    .await?;
    let format = response
        .header("content-type")
        .unwrap_or("audio/mpeg")
        .split(';')
        .next()
        .unwrap_or("audio/mpeg");
    Ok(SpeechResponse {
        audio: MediaAsset::bytes(response.body.to_vec(), Some(format)),
        usage: None,
        provider_metadata: None,
    })
}

pub type SpeechStream = Pin<Box<dyn Stream<Item = Result<SpeechEvent, AIError>> + Send>>;

/// Stream the provider's audio bytes as network chunks arrive.
pub async fn stream(
    client: &reqwest::Client,
    request: SpeechRequest,
) -> Result<SpeechStream, AIError> {
    let body = body(&request);
    let options = http(&request);
    let call = media::prepare(
        &request.model.endpoint,
        request.model.auth.as_ref(),
        options.as_ref(),
        &request,
        &body,
    )
    .await?;
    let response = media::execute_stream(client, &call).await?;
    let media_type = response
        .http
        .headers
        .get("content-type")
        .map(String::as_str)
        .unwrap_or("audio/mpeg")
        .split(';')
        .next()
        .unwrap_or("audio/mpeg")
        .to_string();
    let mut body = response.body;
    let output = async_stream::try_stream! {
        let mut audio = Vec::new();
        while let Some(item) = body.next().await {
            let chunk = item?;
            audio.extend_from_slice(&chunk);
            yield SpeechEvent::AudioDelta(chunk.to_vec());
        }
        yield SpeechEvent::Finish(Box::new(SpeechResponse {
            audio: MediaAsset::bytes(audio, Some(&media_type)),
            usage: None,
            provider_metadata: None,
        }));
    }
    .boxed();
    Ok(output)
}

/// OpenAI-compatible route constructor for custom deployments.
pub fn openai_identity() -> Identity {
    Identity::new("openai-speech", "OpenAI Speech", "openai")
}
