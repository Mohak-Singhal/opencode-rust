//! `packages/ai/src/experimental/realtime.ts`: the voice APIs this workspace speaks, and the one call that starts a
//! session on each. A session is a transport the caller hands to a browser (WebRTC offer/answer) or connects to
//! itself (a WebSocket with a short-lived token); the audio never flows through this process.

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::error::AIError;

const OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
const XAI_BASE_URL: &str = "https://api.x.ai/v1";
const GOOGLE_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
/// A token's life: 60 s, matching `expires_after` upstream.
const TOKEN_LIFETIME_MS: u64 = 60_000;
/// Google mints one token instead of a per-connection secret, so the caller must use it within this window.
const GOOGLE_SESSION_LIFETIME_MS: u64 = 30 * 60_000;

/// One voice API: which provider serves it, which models.dev `api` entry speaks it, and how a caller transports audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Engine {
    pub id: &'static str,
    pub provider: &'static str,
    pub api: &'static str,
    pub transports: &'static [TransportType],
}

/// How a caller transports audio. WebRTC carries the offer/answer; a WebSocket is dialled with a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportType {
    Webrtc,
    Websocket,
}

impl TransportType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Webrtc => "webrtc",
            Self::Websocket => "websocket",
        }
    }
}

pub const ENGINES: &[Engine] = &[
    Engine {
        id: "openai-live",
        provider: "openai",
        api: "live",
        transports: &[TransportType::Webrtc],
    },
    Engine {
        id: "openai-realtime",
        provider: "openai",
        api: "realtime",
        transports: &[TransportType::Webrtc, TransportType::Websocket],
    },
    Engine {
        id: "xai-realtime",
        provider: "xai",
        api: "realtime",
        transports: &[TransportType::Websocket],
    },
    Engine {
        id: "gemini-live",
        provider: "google",
        api: "bidi-generate-content",
        transports: &[TransportType::Websocket],
    },
];

/// The transport the caller asked for. `sdp` is a browser's WebRTC offer.
#[derive(Debug, Clone, PartialEq)]
pub enum TransportInput {
    Webrtc { sdp: String, dcid: Option<f64> },
    Websocket,
}

impl TransportInput {
    pub fn kind(&self) -> TransportType {
        match self {
            Self::Webrtc { .. } => TransportType::Webrtc,
            Self::Websocket => TransportType::Websocket,
        }
    }

    fn to_value(&self) -> Value {
        match self {
            Self::Webrtc { sdp, dcid } => match dcid {
                Some(dcid) => json!({ "type": "webrtc", "sdp": sdp, "dcid": dcid }),
                None => json!({ "type": "webrtc", "sdp": sdp }),
            },
            Self::Websocket => json!({ "type": "websocket" }),
        }
    }
}

/// What the caller connects with, once the provider has minted it.
#[derive(Debug, Clone, PartialEq)]
pub enum Transport {
    Webrtc {
        sdp: String,
    },
    Websocket {
        url: String,
        token: String,
        /// Epoch seconds.
        expires_at: f64,
    },
}

/// The other half of a WebRTC exchange: the provider's answer to the caller's offer.
#[derive(Deserialize)]
struct LiveSessionResponse {
    transport: LiveSessionTransport,
}

#[derive(Deserialize)]
struct LiveSessionTransport {
    sdp: String,
}

/// `expires_after` is OpenAI's; xAI documents only `seconds`.
#[derive(Deserialize)]
struct ClientSecretResponse {
    value: String,
    expires_at: f64,
}

#[derive(Deserialize)]
struct AuthTokenResponse {
    name: String,
}

/// Where a session starts and what authorises it: a provider's API key, or another host of it (OpenCode's GPT-Live)
/// with headers naming the workspace.
#[derive(Debug, Clone)]
pub struct ConnectInput {
    pub engine: Engine,
    pub model: String,
    pub api_key: String,
    pub base_url: Option<String>,
    pub headers: Option<Map<String, Value>>,
    pub session: Option<Map<String, Value>>,
    pub transport: TransportInput,
}

/// Which of an engine's transports applies, or why not instead of posting a request nothing can use.
/// Upstream names the model, not the engine (`realtime.ts`: `${input.model} only supports …`).
pub fn unsupported_transport(
    engine: Engine,
    model: &str,
    requested: TransportType,
) -> Option<String> {
    if engine.transports.contains(&requested) {
        return None;
    }
    let supported = engine
        .transports
        .iter()
        .map(TransportType::as_str)
        .collect::<Vec<_>>();
    Some(format!(
        "{} only supports {} transport",
        model,
        supported.join(", ")
    ))
}

/// Starts a session on `engine`. The session's settings are the caller's, with the model folded in the way every
/// provider expects it.
pub async fn connect(client: &reqwest::Client, input: &ConnectInput) -> Result<Transport, AIError> {
    let engine = input.engine;
    if let Some(message) = unsupported_transport(engine, &input.model, input.transport.kind()) {
        return Err(AIError::invalid_request(message));
    }
    let mut session = input.session.clone().unwrap_or_default();
    session.insert("model".into(), Value::String(input.model.clone()));
    match engine.id {
        "openai-live" => {
            let base = input.base_url.as_deref().unwrap_or(OPENAI_BASE_URL);
            let data: LiveSessionResponse = post_json(
                client,
                engine.id,
                &format!("{base}/live/sessions"),
                &input.api_key,
                None,
                input.headers.as_ref(),
                &json!({ "session": session, "transport": input.transport.to_value() }),
            )
            .await?;
            Ok(Transport::Webrtc {
                sdp: data.transport.sdp,
            })
        }
        "openai-realtime" => match &input.transport {
            TransportInput::Websocket => {
                client_secret(
                    client,
                    engine.id,
                    OPENAI_BASE_URL,
                    &input.model,
                    &input.api_key,
                    &json!({
                        "expires_after": { "anchor": "created_at", "seconds": TOKEN_LIFETIME_MS / 1000 },
                        "session": session,
                    }),
                )
                .await
            }
            TransportInput::Webrtc { sdp, dcid } => {
                // A multipart body, not JSON: the offer and settings are two form fields.
                let query = match dcid {
                    Some(dcid) => format!("?dcid={dcid}"),
                    None => String::new(),
                };
                let form = reqwest::multipart::Form::new()
                    .text("sdp", sdp.clone())
                    .text("session", Value::Object(session.clone()).to_string());
                let response = client
                    .post(format!("{OPENAI_BASE_URL}/realtime/calls{query}"))
                    .bearer_auth(&input.api_key)
                    .multipart(form)
                    .send()
                    .await
                    .map_err(|error| AIError::invalid_output(engine.id, error.to_string()))?;
                let text = response
                    .text()
                    .await
                    .map_err(|error| AIError::invalid_output(engine.id, error.to_string()))?;
                // The answer is the whole body, not a JSON document.
                let answer: String = serde_json::from_str(&text).map_err(|error| {
                    AIError::invalid_output(
                        engine.id,
                        format!("{} returned an invalid response: {error}", engine.id),
                    )
                })?;
                Ok(Transport::Webrtc { sdp: answer })
            }
        },
        "xai-realtime" => {
            client_secret(
                client,
                engine.id,
                XAI_BASE_URL,
                &input.model,
                &input.api_key,
                &json!({ "expires_after": { "seconds": TOKEN_LIFETIME_MS / 1000 } }),
            )
            .await
        }
        "gemini-live" => {
            let now = now_ms();
            let expires_at = now + TOKEN_LIFETIME_MS;
            let mut setup = session.clone();
            setup.insert("model".into(), Value::String(format!("models/{}", input.model)));
            let data: AuthTokenResponse = post_json(
                client,
                engine.id,
                &format!("{GOOGLE_BASE_URL}/auth_tokens"),
                &input.api_key,
                Some("x-goog-api-key"),
                None,
                &json!({
                    "uses": 1,
                    "expireTime": iso8601(now + GOOGLE_SESSION_LIFETIME_MS),
                    "newSessionExpireTime": iso8601(expires_at),
                    "bidiGenerateContentSetup": setup,
                }),
            )
            .await?;
            Ok(Transport::Websocket {
                url: "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContentConstrained"
                    .into(),
                token: data.name,
                expires_at: (expires_at / 1000) as f64,
            })
        }
        other => Err(AIError::invalid_request(format!(
            "no realtime transport speaks {other}"
        ))),
    }
}

/// OpenAI and xAI both hand out a short-lived WebSocket token against the model's URL.
async fn client_secret(
    client: &reqwest::Client,
    route: &str,
    base_url: &str,
    model: &str,
    api_key: &str,
    body: &Value,
) -> Result<Transport, AIError> {
    let data: ClientSecretResponse = post_json(
        client,
        route,
        &format!("{base_url}/realtime/client_secrets"),
        api_key,
        None,
        None,
        body,
    )
    .await?;
    Ok(Transport::Websocket {
        url: format!(
            "{}/realtime?model={}",
            base_url
                .replace("https://", "wss://")
                .replace("http://", "ws://"),
            urlencode(model)
        ),
        token: data.value,
        expires_at: data.expires_at,
    })
}

async fn post_json<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    route: &str,
    url: &str,
    api_key: &str,
    auth_header: Option<&str>,
    headers: Option<&Map<String, Value>>,
    body: &Value,
) -> Result<T, AIError> {
    let mut request = client.post(url).json(body);
    request = match auth_header {
        Some(header) => request.header(header, api_key),
        None => request.bearer_auth(api_key),
    };
    if let Some(headers) = headers {
        for (name, value) in headers {
            if let Some(value) = value.as_str() {
                request = request.header(name, value);
            }
        }
    }
    let response = request
        .send()
        .await
        .map_err(|error| AIError::invalid_output(route, error.to_string()))?;
    let text = response
        .text()
        .await
        .map_err(|error| AIError::invalid_output(route, error.to_string()))?;
    serde_json::from_str(&text).map_err(|error| {
        AIError::invalid_output(
            route,
            format!("{route} returned an invalid response: {error}"),
        )
    })
}

/// `encodeURIComponent` for the characters a model id can carry.
fn urlencode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(byte as char),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

/// Epoch milliseconds as `Date#toISOString` writes them: `2026-01-01T00:00:00.000Z`.
fn iso8601(ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    let millis = ms % 1000;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Days since the epoch to a civil date (Howard Hinnant's `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

#[cfg(test)]
mod tests;
