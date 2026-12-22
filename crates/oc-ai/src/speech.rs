//! Speech synthesis (`packages/ai/src/speech.ts` and `protocols/{openai,xai,google}-speech.ts`).
//! Supports OpenAI/OpenAI-compatible/OpenCode (`/audio/speech`), xAI (`/tts`), and Google/Vertex
//! (`generateContent` with `responseModalities: ["AUDIO"]`).

use crate::error::AIError;
use crate::json::{Object, merge_records};
use crate::media::MediaAsset;
use crate::route::auth::{Auth, bearer_options};
use crate::route::media::{self, Identity, MediaBody, MediaEndpoint, MediaPath};
use crate::types::HttpOptions;
use base64::Engine as _;
use futures::{Stream, StreamExt};
use indexmap::IndexMap;
use serde_json::{Value, json};
use std::pin::Pin;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpeechProtocol {
    #[default]
    OpenAI,
    Xai,
    Google,
}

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
    pub language: Option<String>,
    pub instructions: Option<String>,
    pub provider_options: Option<Object>,
    pub http: Option<HttpOptions>,
}

#[derive(Clone)]
pub struct SpeechModel {
    pub id: String,
    pub provider: String,
    pub protocol: SpeechProtocol,
    pub endpoint: MediaEndpoint<SpeechRequest>,
    pub auth: Arc<dyn Auth>,
    pub http: Option<HttpOptions>,
    pub provider_options: Option<Object>,
}

impl std::fmt::Debug for SpeechModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpeechModel")
            .field("id", &self.id)
            .field("provider", &self.provider)
            .field("protocol", &self.protocol)
            .finish()
    }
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
            protocol: SpeechProtocol::OpenAI,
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
            language: None,
            instructions: None,
            provider_options: None,
            http: None,
        }
    }
}

/// Maps requested speech format names to HTTP `Content-Type` values (`packages/core/src/generate.ts`).
pub fn format_mime(format: Option<&str>) -> &'static str {
    match format.unwrap_or("mp3") {
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "pcm" => "audio/pcm",
        "opus" => "audio/ogg",
        "aac" => "audio/aac",
        "flac" => "audio/flac",
        _ => "application/octet-stream",
    }
}

fn validate_request(request: &SpeechRequest) -> Result<(), AIError> {
    if request.text.is_empty() {
        return Err(AIError::invalid_request("Speech text must not be empty"));
    }
    if let Some(speed) = request.speed
        && (!speed.is_finite() || speed <= 0.0)
    {
        return Err(AIError::invalid_request(
            "Speech speed must be a finite positive number",
        ));
    }
    Ok(())
}

fn body(request: &SpeechRequest) -> Result<MediaBody, AIError> {
    validate_request(request)?;
    let http_opts = http(request);
    match request.model.protocol {
        SpeechProtocol::OpenAI => {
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
            let value = merge_records(&[
                Some(&value),
                http_opts.as_ref().and_then(|options| options.body.as_ref()),
            ])
            .unwrap_or(value);
            Ok(MediaBody::json(value))
        }
        SpeechProtocol::Xai => {
            if request.instructions.is_some() {
                return Err(AIError::unsupported(
                    "media.instructions",
                    "xAI Speech does not support instructions",
                    Some("xai-speech"),
                    None,
                ));
            }
            let format = request.format.as_deref().unwrap_or("mp3");
            if !matches!(format, "mp3" | "wav" | "pcm" | "mulaw" | "alaw") {
                return Err(AIError::unsupported(
                    "media.format",
                    format!(
                        "xAI Speech supports the mp3, wav, pcm, mulaw, and alaw formats, not \"{format}\""
                    ),
                    Some("xai-speech"),
                    None,
                ));
            }
            let mut value = Object::new();
            value.insert("text".into(), json!(request.text));
            value.insert(
                "voice_id".into(),
                json!(request.voice.as_deref().unwrap_or("eve")),
            );
            value.insert(
                "language".into(),
                json!(request.language.as_deref().unwrap_or("auto")),
            );
            value.insert(
                "output_format".into(),
                json!({
                    "codec": format,
                    "sample_rate": 24000,
                }),
            );
            if let Some(speed) = request.speed {
                value.insert("speed".into(), json!(speed));
            }
            let value = merge_records(&[
                Some(&value),
                request.model.provider_options.as_ref(),
                request.provider_options.as_ref(),
                http_opts.as_ref().and_then(|options| options.body.as_ref()),
            ])
            .unwrap_or(value);
            Ok(MediaBody::json(value))
        }
        SpeechProtocol::Google => {
            if request.instructions.is_some() {
                return Err(AIError::unsupported(
                    "media.instructions",
                    "Google Speech does not support instructions",
                    Some("google-speech"),
                    None,
                ));
            }
            if request.speed.is_some() {
                return Err(AIError::unsupported(
                    "media.speed",
                    "Google Speech does not support speed",
                    Some("google-speech"),
                    None,
                ));
            }
            if let Some(format) = request.format.as_deref()
                && format != "pcm"
            {
                return Err(AIError::unsupported(
                    "media.format",
                    "Google Speech only accepts raw PCM as an explicit format; omit it to accept the provider's default output",
                    Some("google-speech"),
                    None,
                ));
            }
            let mut speech_config = Object::new();
            if let Some(voice) = &request.voice {
                speech_config.insert(
                    "voiceConfig".into(),
                    json!({ "prebuiltVoiceConfig": { "voiceName": voice } }),
                );
            }
            if let Some(language) = &request.language {
                speech_config.insert("languageCode".into(), json!(language));
            }
            let mut gen_config = Object::new();
            gen_config.insert("responseModalities".into(), json!(["AUDIO"]));
            if !speech_config.is_empty() {
                gen_config.insert("speechConfig".into(), Value::Object(speech_config));
            }
            let gen_config = merge_records(&[
                Some(&gen_config),
                request.model.provider_options.as_ref(),
                request.provider_options.as_ref(),
            ])
            .unwrap_or(gen_config);
            let mut value = Object::new();
            value.insert(
                "contents".into(),
                json!([{ "role": "user", "parts": [{ "text": request.text }] }]),
            );
            value.insert("generationConfig".into(), Value::Object(gen_config));
            let value = merge_records(&[
                Some(&value),
                http_opts.as_ref().and_then(|options| options.body.as_ref()),
            ])
            .unwrap_or(value);
            Ok(MediaBody::json(value))
        }
    }
}

fn http(request: &SpeechRequest) -> Option<HttpOptions> {
    HttpOptions::merge(&[request.model.http.as_ref(), request.http.as_ref()])
}

fn decode_google_speech(raw: &[u8]) -> Result<(Vec<u8>, String), AIError> {
    let value: Value = serde_json::from_slice(raw).map_err(|error| {
        AIError::invalid_output(
            "google-speech",
            "Google Speech returned an invalid response",
        )
        .with_cause(error)
    })?;
    let mut audio = Vec::new();
    let mut mime: Option<String> = None;
    if let Some(parts) = value
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
    {
        for part in parts {
            if let Some(inline) = part.get("inlineData") {
                if mime.is_none()
                    && let Some(m) = inline.get("mimeType").and_then(Value::as_str)
                {
                    mime = Some(m.to_string());
                }
                if let Some(data) = inline.get("data").and_then(Value::as_str) {
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(data)
                        .map_err(|error| {
                            AIError::invalid_output(
                                "google-speech",
                                "Google Speech returned invalid base64 audio",
                            )
                            .with_cause(error)
                        })?;
                    audio.extend_from_slice(&bytes);
                }
            }
        }
    }
    if audio.is_empty() {
        return Err(AIError::invalid_output(
            "google-speech",
            "Google Speech returned no audio",
        ));
    }
    Ok((audio, mime.unwrap_or_else(|| "audio/pcm".to_string())))
}

pub async fn generate(
    client: &reqwest::Client,
    request: SpeechRequest,
) -> Result<SpeechResponse, AIError> {
    let body = body(&request)?;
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
    if request.model.protocol == SpeechProtocol::Google {
        let (audio, mime) = decode_google_speech(&response.body)?;
        return Ok(SpeechResponse {
            audio: MediaAsset::bytes(audio, Some(&mime)),
            usage: None,
            provider_metadata: None,
        });
    }
    let fallback = format_mime(request.format.as_deref());
    let format = response
        .header("content-type")
        .unwrap_or(fallback)
        .split(';')
        .next()
        .unwrap_or(fallback);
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
    if request.model.protocol == SpeechProtocol::Google {
        let response = generate(client, request).await?;
        let chunk = match &response.audio.source {
            crate::media::MediaSource::Bytes { data, .. } => data.clone(),
            _ => Vec::new(),
        };
        return Ok(futures::stream::iter(vec![
            Ok(SpeechEvent::AudioDelta(chunk)),
            Ok(SpeechEvent::Finish(Box::new(response))),
        ])
        .boxed());
    }
    let body = body(&request)?;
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
    let fallback = format_mime(request.format.as_deref());
    let media_type = response
        .http
        .headers
        .get("content-type")
        .map(String::as_str)
        .unwrap_or(fallback)
        .split(';')
        .next()
        .unwrap_or(fallback)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn req_with(protocol: SpeechProtocol) -> SpeechRequest {
        SpeechRequest {
            model: SpeechModel {
                id: "test-model".into(),
                provider: "test".into(),
                protocol,
                endpoint: MediaEndpoint {
                    base_url: Some("https://example.test".into()),
                    path: MediaPath::Static("/speech".into()),
                    query: IndexMap::new(),
                },
                auth: crate::route::auth::none(),
                http: None,
                provider_options: None,
            },
            text: "hello world".into(),
            voice: Some("alloy".into()),
            format: None,
            speed: None,
            language: None,
            instructions: None,
            provider_options: None,
            http: None,
        }
    }

    #[test]
    fn format_mime_maps_known_and_defaults() {
        assert_eq!(format_mime(Some("mp3")), "audio/mpeg");
        assert_eq!(format_mime(Some("wav")), "audio/wav");
        assert_eq!(format_mime(Some("pcm")), "audio/pcm");
        assert_eq!(format_mime(Some("opus")), "audio/ogg");
        assert_eq!(format_mime(Some("aac")), "audio/aac");
        assert_eq!(format_mime(Some("flac")), "audio/flac");
        assert_eq!(format_mime(None), "audio/mpeg");
    }

    #[test]
    fn xai_rejects_instructions_and_unsupported_format() {
        let mut r = req_with(SpeechProtocol::Xai);
        r.instructions = Some("whisper".into());
        assert!(body(&r).is_err());

        let mut r2 = req_with(SpeechProtocol::Xai);
        r2.format = Some("flac".into());
        assert!(body(&r2).is_err());

        let mut r3 = req_with(SpeechProtocol::Xai);
        r3.format = Some("wav".into());
        assert!(body(&r3).is_ok());
    }

    #[test]
    fn google_rejects_instructions_speed_and_non_pcm() {
        let mut r = req_with(SpeechProtocol::Google);
        r.instructions = Some("loud".into());
        assert!(body(&r).is_err());

        let mut r2 = req_with(SpeechProtocol::Google);
        r2.speed = Some(1.2);
        assert!(body(&r2).is_err());

        let mut r3 = req_with(SpeechProtocol::Google);
        r3.format = Some("mp3".into());
        assert!(body(&r3).is_err());

        let mut r4 = req_with(SpeechProtocol::Google);
        r4.format = Some("pcm".into());
        assert!(body(&r4).is_ok());
    }

    async fn spawn_http_once(
        status: &'static str,
        content_type: &'static str,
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
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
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
    async fn openai_speech_sends_bearer_and_returns_audio_bytes() {
        let (base, srv) = spawn_http_once("200 OK", "audio/mpeg", vec![1, 2, 3, 4]).await;
        let model = SpeechModel::openai("tts-1", Some("sk-local-test".into()), Some(base), None);
        let req = SpeechRequest::new(model, "hello world");
        let client = reqwest::Client::new();
        let res = generate(&client, req).await.expect("speech ok");
        let raw_req = srv.await.expect("srv");
        assert!(raw_req.starts_with("POST /audio/speech "));
        assert!(
            raw_req
                .to_ascii_lowercase()
                .contains("authorization: bearer sk-local-test")
        );
        match res.audio.source {
            crate::media::MediaSource::Bytes { data, .. } => assert_eq!(data, vec![1, 2, 3, 4]),
            _ => panic!("expected bytes"),
        }
    }

    #[tokio::test]
    async fn google_speech_decodes_inline_audio_payload() {
        let encoded = base64::engine::general_purpose::STANDARD.encode([9u8, 8, 7, 6]);
        let payload = json!({
            "candidates": [{
                "content": {
                    "parts": [{ "inlineData": { "mimeType": "audio/pcm", "data": encoded } }]
                }
            }]
        })
        .to_string()
        .into_bytes();
        let (base, _srv) = spawn_http_once("200 OK", "application/json", payload).await;
        let mut r = req_with(SpeechProtocol::Google);
        r.model.endpoint.base_url = Some(base);
        r.format = Some("pcm".into());
        let client = reqwest::Client::new();
        let res = generate(&client, r).await.expect("google speech ok");
        match res.audio.source {
            crate::media::MediaSource::Bytes { data, .. } => assert_eq!(data, vec![9, 8, 7, 6]),
            _ => panic!("expected bytes"),
        }
    }

    #[tokio::test]
    async fn speech_propagates_provider_http_error() {
        let (base, _srv) = spawn_http_once(
            "401 Unauthorized",
            "application/json",
            br#"{"error":{"message":"bad key"}}"#.to_vec(),
        )
        .await;
        let model = SpeechModel::openai("tts-1", Some("bad".into()), Some(base), None);
        let req = SpeechRequest::new(model, "hello");
        let client = reqwest::Client::new();
        let err = generate(&client, req).await.expect_err("must fail on 401");
        assert!(err.http.as_ref().is_some_and(|h| h.status == 401));
    }
}
