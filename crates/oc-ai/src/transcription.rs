//! Audio transcription (`packages/ai/src/transcription.ts` and
//! `protocols/{openai,deepgram,google}-transcription.ts`).
//! Supports OpenAI/OpenAI-compatible/OpenCode (`/audio/transcriptions`), Deepgram (`/v1/listen`),
//! and Google/Vertex (`generateContent`).

use crate::error::AIError;
use crate::image;
use crate::json::Object;
use crate::media::MediaAsset;
use crate::route::auth::{Auth, bearer_options};
use crate::route::media::{self, FormData, MediaBody, MediaEndpoint, MediaPath};
use crate::types::HttpOptions;
use base64::Engine as _;
use futures::{Stream, StreamExt};
use indexmap::IndexMap;
use serde_json::{Value, json};
use std::pin::Pin;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TranscriptionProtocol {
    #[default]
    OpenAI,
    Deepgram,
    Google,
}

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

#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    pub text: String,
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub speaker: Option<String>,
    pub confidence: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TranscriptionResponse {
    pub text: String,
    pub language: Option<String>,
    pub duration_seconds: Option<f64>,
    pub segments: Vec<Segment>,
    pub words: Vec<Word>,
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
    pub protocol: TranscriptionProtocol,
    pub endpoint: MediaEndpoint<TranscriptionRequest>,
    pub auth: Arc<dyn Auth>,
    pub http: Option<HttpOptions>,
    pub provider_options: Option<Object>,
}

impl std::fmt::Debug for TranscriptionModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TranscriptionModel")
            .field("id", &self.id)
            .field("provider", &self.provider)
            .field("protocol", &self.protocol)
            .finish()
    }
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
            protocol: TranscriptionProtocol::OpenAI,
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

/// Transcribe one audio asset using the model's protocol.
pub async fn generate(
    client: &reqwest::Client,
    request: TranscriptionRequest,
) -> Result<TranscriptionResponse, AIError> {
    let (encoded, media_type) = image::materialize(client, &request.audio).await?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&encoded)
        .map_err(|error| {
            AIError::invalid_request(format!("Invalid transcription audio: {error}"))
        })?;
    if bytes.is_empty() {
        return Err(AIError::invalid_request(
            "Transcription audio must not be empty",
        ));
    }
    match request.model.protocol {
        TranscriptionProtocol::OpenAI => generate_openai(client, request, bytes, media_type).await,
        TranscriptionProtocol::Deepgram => {
            generate_deepgram(client, request, bytes, media_type).await
        }
        TranscriptionProtocol::Google => {
            generate_google(client, request, encoded, media_type).await
        }
    }
}

async fn generate_openai(
    client: &reqwest::Client,
    request: TranscriptionRequest,
    bytes: Vec<u8>,
    media_type: String,
) -> Result<TranscriptionResponse, AIError> {
    let filename = match media_type.as_str() {
        "audio/wav" | "audio/x-wav" => "audio.wav",
        "audio/mp4" | "audio/m4a" => "audio.m4a",
        "audio/ogg" => "audio.ogg",
        "audio/flac" => "audio.flac",
        "audio/webm" => "audio.webm",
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
    form.append("response_format", "verbose_json");
    match request.timestamps {
        TimestampGranularity::Segment => {
            form.append("timestamp_granularities[]", "segment");
        }
        TimestampGranularity::Word => {
            form.append("timestamp_granularities[]", "word");
            form.append("timestamp_granularities[]", "segment");
        }
        TimestampGranularity::None => {}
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
        out.http = Some(Box::new(response.http.clone()));
        out.cause = Some(error.to_string());
        out
    })?;
    decode_transcript(&value)
}

async fn generate_deepgram(
    client: &reqwest::Client,
    request: TranscriptionRequest,
    bytes: Vec<u8>,
    media_type: String,
) -> Result<TranscriptionResponse, AIError> {
    let mut query: IndexMap<String, Vec<String>> = IndexMap::new();
    query.insert("model".into(), vec![request.model.id.clone()]);
    query.insert("smart_format".into(), vec!["true".into()]);
    if let Some(language) = &request.language {
        query.insert("language".into(), vec![language.clone()]);
    } else {
        query.insert("detect_language".into(), vec!["true".into()]);
    }
    if request.diarize {
        query.insert("diarize_model".into(), vec!["latest".into()]);
    }
    if request.diarize || request.timestamps == TimestampGranularity::Segment {
        query.insert("utterances".into(), vec!["true".into()]);
    }
    let body = MediaBody::Binary {
        value: bytes,
        content_type: media_type,
        query: Some(query),
    };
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
        AIError::invalid_output(
            "deepgram-transcription",
            "Deepgram returned an invalid response",
        )
        .with_body(response.text())
        .with_cause(error)
    })?;
    let channel = value.pointer("/results/channels/0").ok_or_else(|| {
        AIError::invalid_output("deepgram-transcription", "Deepgram returned no transcript")
    })?;
    let alternative = channel.pointer("/alternatives/0").ok_or_else(|| {
        AIError::invalid_output("deepgram-transcription", "Deepgram returned no transcript")
    })?;
    let text = alternative
        .get("transcript")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let words: Vec<Word> = alternative
        .get("words")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|w| {
            let word = w
                .get("punctuated_word")
                .or_else(|| w.get("word"))
                .and_then(Value::as_str)?
                .to_string();
            Some(Word {
                text: word,
                start_seconds: w.get("start")?.as_f64()?,
                end_seconds: w.get("end")?.as_f64()?,
                speaker: w
                    .get("speaker")
                    .and_then(Value::as_i64)
                    .map(|s| s.to_string()),
                confidence: w.get("confidence").and_then(Value::as_f64),
            })
        })
        .collect();
    let segments: Vec<Segment> = value
        .pointer("/results/utterances")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|u| {
            Some(Segment {
                text: u.get("transcript")?.as_str()?.to_string(),
                start_seconds: u.get("start")?.as_f64()?,
                end_seconds: u.get("end")?.as_f64()?,
                speaker: u
                    .get("speaker")
                    .and_then(Value::as_i64)
                    .map(|s| s.to_string()),
            })
        })
        .collect();
    Ok(TranscriptionResponse {
        text,
        language: channel
            .get("detected_language")
            .and_then(Value::as_str)
            .map(str::to_lowercase),
        duration_seconds: value.pointer("/metadata/duration").and_then(Value::as_f64),
        segments,
        words,
        provider_metadata: value.as_object().cloned(),
    })
}

async fn generate_google(
    client: &reqwest::Client,
    request: TranscriptionRequest,
    encoded: String,
    media_type: String,
) -> Result<TranscriptionResponse, AIError> {
    if request.timestamps == TimestampGranularity::Word {
        return Err(AIError::unsupported(
            "media.timestamps",
            "Google Transcription does not support word-level timestamps",
            Some("google-transcription"),
            None,
        ));
    }
    let mut instruction = String::from("Transcribe the following audio accurately.");
    if let Some(lang) = &request.language {
        instruction.push_str(&format!(" Language: {lang}."));
    }
    if let Some(prompt) = &request.prompt {
        instruction.push_str(&format!(" Context: {prompt}"));
    }
    let mut value = Object::new();
    value.insert(
        "contents".into(),
        json!([{
            "role": "user",
            "parts": [
                { "text": instruction },
                { "inlineData": { "mimeType": media_type, "data": encoded } }
            ]
        }]),
    );
    let body = MediaBody::json(value);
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
    let parsed: Value = serde_json::from_slice(&response.body).map_err(|error| {
        AIError::invalid_output(
            "google-transcription",
            "Google Transcription returned an invalid response",
        )
        .with_body(response.text())
        .with_cause(error)
    })?;
    let text = parsed
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default();
    Ok(TranscriptionResponse {
        text,
        language: request.language.map(|l| l.to_lowercase()),
        duration_seconds: None,
        segments: Vec::new(),
        words: Vec::new(),
        provider_metadata: parsed.as_object().cloned(),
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
    let words = value
        .get("words")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| {
            Some(Word {
                text: row
                    .get("word")
                    .or_else(|| row.get("text"))?
                    .as_str()?
                    .to_string(),
                start_seconds: row.get("start")?.as_f64()?,
                end_seconds: row.get("end")?.as_f64()?,
                speaker: row
                    .get("speaker_id")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                confidence: row.get("confidence").and_then(Value::as_f64),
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
        words,
        provider_metadata: value.as_object().cloned(),
    })
}

/// Stream OpenAI's transcription delta, segment, and completed transcript events.
pub async fn stream(
    client: &reqwest::Client,
    request: TranscriptionRequest,
) -> Result<TranscriptionStream, AIError> {
    if request.model.protocol != TranscriptionProtocol::OpenAI
        || request.model.id.starts_with("whisper")
    {
        let response = generate(client, request).await?;
        return Ok(
            futures::stream::once(async move { Ok(TranscriptionEvent::Finish(response)) }).boxed(),
        );
    }
    let (encoded, media_type) = image::materialize(client, &request.audio).await?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_transcript_parses_text_segments_and_words() {
        let payload = json!({
            "text": "Hello world",
            "language": "EN",
            "duration": 2.5,
            "segments": [
                { "text": "Hello world", "start": 0.0, "end": 2.5, "speaker_id": "spk_0" }
            ],
            "words": [
                { "word": "Hello", "start": 0.0, "end": 1.0, "speaker_id": "spk_0", "confidence": 0.98 },
                { "text": "world", "start": 1.1, "end": 2.5, "confidence": 0.95 }
            ]
        });
        let decoded = decode_transcript(&payload).expect("valid transcript");
        assert_eq!(decoded.text, "Hello world");
        assert_eq!(decoded.language.as_deref(), Some("en"));
        assert_eq!(decoded.duration_seconds, Some(2.5));
        assert_eq!(decoded.segments.len(), 1);
        assert_eq!(decoded.segments[0].speaker.as_deref(), Some("spk_0"));
        assert_eq!(decoded.words.len(), 2);
        assert_eq!(decoded.words[0].text, "Hello");
        assert_eq!(decoded.words[0].confidence, Some(0.98));
        assert_eq!(decoded.words[1].text, "world");
        assert_eq!(decoded.words[1].speaker, None);
    }

    #[test]
    fn decode_transcript_rejects_missing_text() {
        let payload = json!({ "language": "en", "duration": 1.0 });
        let err = decode_transcript(&payload).expect_err("missing text must fail");
        assert!(err.message.contains("no text"));
    }

    #[test]
    fn openai_model_defaults_to_openai_endpoint() {
        let model =
            TranscriptionModel::openai("gpt-4o-transcribe", Some("sk-test".into()), None, None);
        assert_eq!(model.provider, "openai");
        assert_eq!(model.protocol, TranscriptionProtocol::OpenAI);
        assert_eq!(
            model.endpoint.base_url.as_deref(),
            Some("https://api.openai.com/v1")
        );
        assert!(matches!(
            model.endpoint.path,
            MediaPath::Static(ref p) if p == "/audio/transcriptions"
        ));
    }

    #[tokio::test]
    async fn generate_rejects_empty_audio() {
        let client = reqwest::Client::new();
        let model = TranscriptionModel::openai("whisper-1", Some("sk-test".into()), None, None);
        let req =
            TranscriptionRequest::new(model, MediaAsset::bytes(Vec::new(), Some("audio/wav")));
        let err = generate(&client, req)
            .await
            .expect_err("empty audio must fail");
        assert!(err.message.contains("must not be empty"));
    }

    #[tokio::test]
    async fn generate_google_rejects_word_timestamps() {
        let client = reqwest::Client::new();
        let model = TranscriptionModel {
            id: "gemini-2.5-flash".into(),
            provider: "google".into(),
            protocol: TranscriptionProtocol::Google,
            endpoint: MediaEndpoint {
                base_url: Some("https://example.invalid".into()),
                path: MediaPath::Static("/generateContent".into()),
                query: IndexMap::new(),
            },
            auth: crate::route::auth::none(),
            http: None,
            provider_options: None,
        };
        let mut req =
            TranscriptionRequest::new(model, MediaAsset::bytes(vec![1, 2, 3], Some("audio/wav")));
        req.timestamps = TimestampGranularity::Word;
        let err = generate(&client, req)
            .await
            .expect_err("google word timestamps unsupported");
        assert!(err.message.contains("word-level timestamps"));
    }

    async fn spawn_http_once(
        status: &'static str,
        resp_body: Vec<u8>,
    ) -> (String, tokio::task::JoinHandle<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let header = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                resp_body.len()
            );
            let _ = sock.write_all(header.as_bytes()).await;
            let _ = sock.write_all(&resp_body).await;
            let _ = sock.shutdown().await;
            req
        });
        (format!("http://{addr}"), handle)
    }

    #[tokio::test]
    async fn openai_transcription_posts_multipart_and_decodes_response() {
        let payload = json!({
            "text": "hello from fixture",
            "language": "EN",
            "duration": 1.25
        })
        .to_string()
        .into_bytes();
        let (base, srv) = spawn_http_once("200 OK", payload).await;
        let model =
            TranscriptionModel::openai("whisper-1", Some("sk-tx-test".into()), Some(base), None);
        let req =
            TranscriptionRequest::new(model, MediaAsset::bytes(vec![1, 2, 3], Some("audio/wav")));
        let res = generate(&reqwest::Client::new(), req)
            .await
            .expect("openai transcription ok");
        let raw_req = srv.await.expect("srv");
        assert!(raw_req.starts_with("POST /audio/transcriptions "));
        assert!(
            raw_req
                .to_ascii_lowercase()
                .contains("authorization: bearer sk-tx-test")
        );
        assert_eq!(res.text, "hello from fixture");
        assert_eq!(res.language.as_deref(), Some("en"));
        assert_eq!(res.duration_seconds, Some(1.25));
    }

    #[tokio::test]
    async fn deepgram_transcription_decodes_words_and_utterances() {
        let payload = json!({
            "metadata": { "duration": 2.0 },
            "results": {
                "channels": [{
                    "detected_language": "EN",
                    "alternatives": [{
                        "transcript": "hi there",
                        "words": [
                            { "punctuated_word": "hi", "start": 0.0, "end": 0.5, "speaker": 0, "confidence": 0.99 }
                        ]
                    }]
                }],
                "utterances": [
                    { "transcript": "hi there", "start": 0.0, "end": 2.0, "speaker": 0 }
                ]
            }
        })
        .to_string()
        .into_bytes();
        let (base, srv) = spawn_http_once("200 OK", payload).await;
        let model = TranscriptionModel {
            id: "nova-3".into(),
            provider: "deepgram".into(),
            protocol: TranscriptionProtocol::Deepgram,
            endpoint: MediaEndpoint {
                base_url: Some(base),
                path: MediaPath::Static("/v1/listen".into()),
                query: IndexMap::new(),
            },
            auth: crate::route::auth::none(),
            http: None,
            provider_options: None,
        };
        let mut req =
            TranscriptionRequest::new(model, MediaAsset::bytes(vec![1, 2, 3], Some("audio/wav")));
        req.timestamps = TimestampGranularity::Segment;
        let res = generate(&reqwest::Client::new(), req)
            .await
            .expect("deepgram ok");
        let raw_req = srv.await.expect("srv");
        assert!(raw_req.starts_with("POST /v1/listen?"));
        assert_eq!(res.text, "hi there");
        assert_eq!(res.language.as_deref(), Some("en"));
        assert_eq!(res.words.len(), 1);
        assert_eq!(res.words[0].text, "hi");
        assert_eq!(res.segments.len(), 1);
    }

    #[tokio::test]
    async fn google_transcription_decodes_candidate_text() {
        let payload = json!({
            "candidates": [{
                "content": { "parts": [{ "text": "google transcript" }] }
            }]
        })
        .to_string()
        .into_bytes();
        let (base, _srv) = spawn_http_once("200 OK", payload).await;
        let model = TranscriptionModel {
            id: "gemini-2.5-flash".into(),
            provider: "google".into(),
            protocol: TranscriptionProtocol::Google,
            endpoint: MediaEndpoint {
                base_url: Some(base),
                path: MediaPath::Static("/generateContent".into()),
                query: IndexMap::new(),
            },
            auth: crate::route::auth::none(),
            http: None,
            provider_options: None,
        };
        let mut req =
            TranscriptionRequest::new(model, MediaAsset::bytes(vec![4, 5, 6], Some("audio/wav")));
        req.language = Some("EN".into());
        let res = generate(&reqwest::Client::new(), req)
            .await
            .expect("google ok");
        assert_eq!(res.text, "google transcript");
        assert_eq!(res.language.as_deref(), Some("en"));
    }
}
