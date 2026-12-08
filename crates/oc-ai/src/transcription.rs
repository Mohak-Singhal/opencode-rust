//! Audio transcription. This module exposes a resumable route shape and an OpenAI-compatible multipart
//! implementation for `/audio/transcriptions`.

use crate::error::AIError;
use crate::image;
use crate::json::Object;
use crate::media::MediaAsset;
use crate::route::auth::{Auth, bearer_options};
use crate::route::media::{self, FormData, MediaBody, MediaEndpoint, MediaPath};
use crate::types::HttpOptions;
use futures::{Stream, StreamExt};
use indexmap::IndexMap;
use serde_json::Value;
use std::pin::Pin;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimestampGranularity {
    None,
    Segment,
    Word,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub text: String,
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub speaker: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TranscriptionResponse {
    pub text: String,
    pub language: Option<String>,
    pub duration_seconds: Option<f64>,
    pub segments: Vec<Segment>,
    pub provider_metadata: Option<Object>,
}

#[derive(Debug, Clone)]
pub enum TranscriptionEvent {
    TextDelta(String),
    Segment(Segment),
    Finish(TranscriptionResponse),
}

pub type TranscriptionStream =
    Pin<Box<dyn Stream<Item = Result<TranscriptionEvent, AIError>> + Send>>;

#[derive(Clone)]
pub struct TranscriptionModel {
    pub id: String,
    pub provider: String,
    pub endpoint: MediaEndpoint<TranscriptionRequest>,
    pub auth: Arc<dyn Auth>,
    pub http: Option<HttpOptions>,
    pub provider_options: Option<Object>,
}

#[derive(Clone)]
pub struct TranscriptionRequest {
    pub model: TranscriptionModel,
    pub audio: MediaAsset,
    pub language: Option<String>,
    pub prompt: Option<String>,
    pub timestamps: TimestampGranularity,
    pub diarize: bool,
    pub provider_options: Option<Object>,
    pub http: Option<HttpOptions>,
}

impl TranscriptionModel {
    pub fn openai(
        id: impl Into<String>,
        api_key: Option<String>,
        base_url: Option<String>,
        http: Option<HttpOptions>,
    ) -> Self {
        let endpoint = MediaEndpoint {
            base_url: Some(base_url.unwrap_or_else(|| "https://api.openai.com/v1".into())),
            path: MediaPath::Static("/audio/transcriptions".into()),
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

impl TranscriptionRequest {
    pub fn new(model: TranscriptionModel, audio: MediaAsset) -> Self {
        Self {
            model,
            audio,
            language: None,
            prompt: None,
            timestamps: TimestampGranularity::None,
            diarize: false,
            provider_options: None,
            http: None,
        }
    }
}

fn merged_http(request: &TranscriptionRequest) -> Option<HttpOptions> {
    HttpOptions::merge(&[request.model.http.as_ref(), request.http.as_ref()])
}

/// Transcribe one audio asset with an OpenAI-compatible endpoint. URL assets are downloaded before multipart upload.
pub async fn generate(
    client: &reqwest::Client,
    request: TranscriptionRequest,
) -> Result<TranscriptionResponse, AIError> {
    let (encoded, media_type) = image::materialize(client, &request.audio).await?;
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|error| {
            AIError::invalid_request(format!("Invalid transcription audio: {error}"))
        })?;
    let filename = match media_type.as_str() {
        "audio/wav" => "audio.wav",
        "audio/mp4" => "audio.m4a",
        "audio/ogg" => "audio.ogg",
        "audio/flac" => "audio.flac",
        _ => "audio.mp3",
    };
    let mut form = FormData::new();
    form.append_file("file", bytes, media_type, filename);
    form.append("model", request.model.id.clone());
    if let Some(language) = &request.language {
        form.append("language", language);
    }
    if let Some(prompt) = &request.prompt {
        form.append("prompt", prompt);
    }
    form.append(
        "response_format",
        if request.timestamps == TimestampGranularity::None {
            "verbose_json"
        } else {
            "verbose_json"
        },
    );
    if request.timestamps != TimestampGranularity::None {
        form.append(
            "timestamp_granularities[]",
            match request.timestamps {
                TimestampGranularity::Segment => "segment",
                TimestampGranularity::Word => "word",
                TimestampGranularity::None => "segment",
            },
        );
    }
    for options in [
        request.model.provider_options.as_ref(),
        request.provider_options.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        for (key, value) in options {
            form.append(
                key,
                value
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| value.to_string()),
            );
        }
    }
    let body = MediaBody::Multipart(form);
    let http = merged_http(&request);
    let response = media::submit(
        client,
        &request.model.endpoint,
        request.model.auth.as_ref(),
        http.as_ref(),
        &request,
        &body,
    )
    .await?;
    let value: Value = serde_json::from_slice(&response.body).map_err(|error| {
        let mut out = AIError::invalid_output(
            "openai-transcription",
            "OpenAI Transcription returned an invalid response",
        );
        out.body = Some(response.text());
        out.http = Some(response.http.clone());
        out.cause = Some(error.to_string());
        out
    })?;
    let text = value
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            AIError::invalid_output("openai-transcription", "Transcription response has no text")
        })?
        .to_string();
    let segments = value
        .get("segments")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| {
            Some(Segment {
                text: row.get("text")?.as_str()?.to_string(),
                start_seconds: row.get("start")?.as_f64()?,
                end_seconds: row.get("end")?.as_f64()?,
                speaker: row
                    .get("speaker_id")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            })
        })
        .collect();
    Ok(TranscriptionResponse {
        text,
        language: value
            .get("language")
            .and_then(Value::as_str)
            .map(str::to_lowercase),
        duration_seconds: value.get("duration").and_then(Value::as_f64),
        segments,
        provider_metadata: Some(value.as_object().cloned().unwrap_or_default()),
    })
}

fn decode_transcript(value: &Value) -> Result<TranscriptionResponse, AIError> {
    let text = value
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            AIError::invalid_output("openai-transcription", "Transcription response has no text")
        })?
        .to_string();
    let segments = value
        .get("segments")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| {
            Some(Segment {
                text: row.get("text")?.as_str()?.to_string(),
                start_seconds: row.get("start")?.as_f64()?,
                end_seconds: row.get("end")?.as_f64()?,
                speaker: row
                    .get("speaker_id")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            })
        })
        .collect();
    Ok(TranscriptionResponse {
        text,
        language: value
            .get("language")
            .and_then(Value::as_str)
            .map(str::to_lowercase),
        duration_seconds: value.get("duration").and_then(Value::as_f64),
        segments,
        provider_metadata: value.as_object().cloned(),
    })
}

/// Stream OpenAI's transcription delta, segment, and completed transcript events.
pub async fn stream(
    client: &reqwest::Client,
    request: TranscriptionRequest,
) -> Result<TranscriptionStream, AIError> {
    if request.model.id.starts_with("whisper") {
        let response = generate(client, request).await?;
        return Ok(
            futures::stream::once(async move { Ok(TranscriptionEvent::Finish(response)) }).boxed(),
        );
    }
    let (encoded, media_type) = image::materialize(client, &request.audio).await?;
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|error| {
            AIError::invalid_request(format!("Invalid transcription audio: {error}"))
        })?;
    let filename = match media_type.as_str() {
        "audio/wav" => "audio.wav",
        "audio/mp4" => "audio.m4a",
        "audio/ogg" => "audio.ogg",
        "audio/flac" => "audio.flac",
        _ => "audio.mp3",
    };
    let mut form = FormData::new();
    form.append_file("file", bytes, media_type, filename);
    form.append("model", request.model.id.clone());
    form.append("stream", "true");
    if let Some(language) = &request.language {
        form.append("language", language);
    }
    if let Some(prompt) = &request.prompt {
        form.append("prompt", prompt);
    }
    for options in [
        request.model.provider_options.as_ref(),
        request.provider_options.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        for (key, value) in options {
            form.append(
                key,
                value
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| value.to_string()),
            );
        }
    }
    let body = MediaBody::Multipart(form);
    let http = merged_http(&request);
    let call = media::prepare(
        &request.model.endpoint,
        request.model.auth.as_ref(),
        http.as_ref(),
        &request,
        &body,
    )
    .await?;
    let response = media::execute_stream(client, &call).await?;
    let mut bytes = response.body;
    let http = response.http;
    let output = async_stream::try_stream! {
        let mut framer = crate::route::framing::Framer::new(&crate::route::Framing::Sse);
        let mut finished = false;
        while let Some(chunk) = bytes.next().await {
            for frame in framer.push(&chunk?)? {
                let crate::route::framing::Frame::Text(raw) = frame else { continue };
                let event: Value = serde_json::from_str(&raw).map_err(|error| AIError::invalid_output("openai-transcription", "Invalid transcription stream event").with_body(raw.clone()).with_cause(error))?;
                match event.get("type").and_then(Value::as_str).unwrap_or("") {
                    "transcript.text.delta" => {
                        if let Some(delta) = event.get("delta").and_then(Value::as_str) { yield TranscriptionEvent::TextDelta(delta.to_string()); }
                    }
                    "transcript.text.segment" => {
                        if let (Some(text), Some(start), Some(end)) = (event.get("text").and_then(Value::as_str), event.get("start").and_then(Value::as_f64), event.get("end").and_then(Value::as_f64)) {
                            yield TranscriptionEvent::Segment(Segment { text: text.trim().to_string(), start_seconds: start, end_seconds: end, speaker: event.get("speaker").and_then(Value::as_str).map(str::to_string) });
                        }
                    }
                    "transcript.text.done" => {
                        let transcript = decode_transcript(&event)?;
                        finished = true;
                        yield TranscriptionEvent::Finish(transcript);
                    }
                    "error" => Err(AIError::invalid_output("openai-transcription", event.pointer("/error/message").and_then(Value::as_str).unwrap_or("Transcription stream failed")).with_body(raw))?,
                    _ => {}
                }
            }
        }
        for frame in framer.finish()? {
            let crate::route::framing::Frame::Text(raw) = frame else { continue };
            let event: Value = serde_json::from_str(&raw).map_err(|error| AIError::invalid_output("openai-transcription", "Invalid transcription stream event").with_body(raw.clone()).with_cause(error))?;
            if event.get("type").and_then(Value::as_str) == Some("transcript.text.done") {
                finished = true;
                yield TranscriptionEvent::Finish(decode_transcript(&event)?);
            }
        }
        if !finished { Err(AIError::invalid_output("openai-transcription", "Transcription stream ended without a completed event").with_http(Some(http.clone())))?; }
    }.boxed();
    Ok(output)
}
