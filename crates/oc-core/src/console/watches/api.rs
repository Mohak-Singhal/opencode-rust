//! HTTP calls to the Console watch API: create, list, cancel, and response handling.

use oc_tools::ToolError;
use oc_tools::tool::ErrorCause;
use serde_json::{Map, Value, json};

use super::{DELETED_RETENTION_MS, Member, deleted_key, streak_key};

/// A number as JSON stores it (`JSON.stringify`: integral values without a fraction).
pub(super) fn js_number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.007_199_254_740_992e15 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

/// Later events for a deleted session are acknowledged, not left for another machine; the marks outlive Console's
/// inbox, then go.
pub(super) async fn forget(member: &Member, session_id: &str) -> Result<(), String> {
    let host = &member.host;
    let now = host.now();
    for (key, value) in host.storage_scan("watch-deleted:", 200) {
        if let Some(at) = value.as_f64()
            && now as f64 - at > DELETED_RETENTION_MS as f64
        {
            host.storage_remove(&key);
        }
    }
    host.storage_set(&deleted_key(session_id), json!(now));
    host.storage_remove(&streak_key(session_id));
    cancel_session(member, session_id).await
}

// ---- Console requests ---------------------------------------------------------------------------

pub(super) struct Response {
    pub(super) status: u16,
    pub(super) body: String,
}

pub(super) async fn call(
    member: &Member,
    method: reqwest::Method,
    path: &str,
    body: Option<&Value>,
) -> Result<Response, String> {
    let console = member.console();
    let url = format!("{}{path}", console.server);
    let headers = (console.headers)().await?;
    let mut request = member
        .http
        .request(method.clone(), &url)
        .header("accept", "application/json");
    for (name, value) in headers {
        request = request.header(name, value);
    }
    request = request.header("user-agent", member.host.user_agent());
    if let Some(body) = body {
        request = request
            .header("content-type", "application/json")
            .body(body.to_string());
    }
    let transport = |_: reqwest::Error| format!("Transport error ({method} {url})");
    let response = request.send().await.map_err(transport)?;
    let status = response.status().as_u16();
    let body = response.text().await.map_err(transport)?;
    Ok(Response { status, body })
}

/// Why a Console request failed.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Failure {
    /// Console refused it (`ToolFailure` with `metadata.status`).
    Refused { message: String, status: u16 },
    /// Anything else: the request or its answer failed.
    Unanswered(String),
}

impl Failure {
    pub(super) fn message(&self) -> String {
        match self {
            Failure::Refused { message, .. } | Failure::Unanswered(message) => message.clone(),
        }
    }

    /// The tool failure the model reads: a refusal in Console's words, otherwise `OpenCode Console didn't answer`
    /// caused by what failed.
    pub(super) fn tool_error(self) -> ToolError {
        match self {
            Failure::Refused { message, status } => {
                let mut metadata = Map::new();
                metadata.insert("status".into(), json!(status));
                ToolError::new(message).with_metadata(metadata)
            }
            Failure::Unanswered(cause) => {
                ToolError::with_cause("OpenCode Console didn't answer", ErrorCause::Error(cause))
            }
        }
    }
}

/// `expectOk`: the answer when Console accepted the request, otherwise a refusal saying why.
pub(super) fn expect_ok(response: Response) -> Result<Response, Failure> {
    if (200..300).contains(&response.status) {
        return Ok(response);
    }
    let problem = serde_json::from_str::<Value>(&response.body)
        .ok()
        .filter(|body| {
            body.is_object()
                && body.get("message").is_none_or(Value::is_string)
                && body.get("limit").is_none_or(Value::is_number)
        });
    let limit = problem
        .as_ref()
        .and_then(|p| p.get("limit"))
        .and_then(Value::as_f64);
    let message = match limit {
        Some(limit) => format!(
            "This member already keeps the most watches Console allows ({}). Stop one with unwatch first.",
            crate::v1_import::js_stringify(&js_number(limit))
        ),
        None if response.status == 404 => {
            "Event watches are off for this OpenCode Console workspace.".to_string()
        }
        None => problem
            .as_ref()
            .and_then(|p| p.get("message"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("OpenCode Console answered {}", response.status)),
    };
    Err(Failure::Refused {
        message,
        status: response.status,
    })
}

pub(super) async fn request(
    member: &Member,
    method: reqwest::Method,
    path: &str,
    body: Option<&Value>,
) -> Result<Value, Failure> {
    let response = call(member, method, path, body)
        .await
        .map_err(Failure::Unanswered)?;
    let response = expect_ok(response)?;
    serde_json::from_str(&response.body)
        .map_err(|e| Failure::Unanswered(format!("SyntaxError: {e}")))
}

/// `Watch` as Console answers it, read like its schema: the known fields in the schema's order.
pub(super) fn decode_watch(value: &Value) -> Option<Value> {
    let mut out = Map::new();
    for key in ["id", "sessionID", "routingKey", "mode", "expiresAt"] {
        out.insert(key.into(), json!(value.get(key)?.as_str()?));
    }
    for key in ["serverSlug", "eventType"] {
        match value.get(key) {
            None => {}
            Some(Value::String(s)) => {
                out.insert(key.into(), json!(s));
            }
            Some(_) => return None,
        }
    }
    match value.get("arguments") {
        None => {}
        Some(Value::Object(arguments)) => {
            out.insert("arguments".into(), Value::Object(arguments.clone()));
        }
        Some(_) => return None,
    }
    Some(Value::Object(out))
}

pub(super) fn invalid(what: &str) -> Failure {
    Failure::Unanswered(format!("Expected {what}"))
}

/// Watches a link, shorthand or target (`{target}`), or one event type of a server (`{server, event, arguments}`).
pub(super) async fn create(
    member: &Member,
    session_id: &str,
    watched: Map<String, Value>,
) -> Result<Value, Failure> {
    let mut body = Map::new();
    body.insert("sessionID".into(), json!(session_id));
    body.extend(watched);
    let answer = request(
        member,
        reqwest::Method::POST,
        "/api/event-watches",
        Some(&Value::Object(body)),
    )
    .await?;
    decode_watch(&answer).ok_or_else(|| invalid("a watch"))
}

pub(super) async fn list(member: &Member) -> Result<Vec<Value>, Failure> {
    let answer = request(member, reqwest::Method::GET, "/api/event-watches", None).await?;
    answer
        .get("watches")
        .and_then(Value::as_array)
        .and_then(|list| list.iter().map(decode_watch).collect::<Option<Vec<_>>>())
        .ok_or_else(|| invalid("{ watches }"))
}

pub(super) async fn cancel_session(member: &Member, session_id: &str) -> Result<(), String> {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("sessionID", session_id)
        .finish();
    let response = call(
        member,
        reqwest::Method::DELETE,
        &format!("/api/event-watches?{query}"),
        None,
    )
    .await?;
    if (200..300).contains(&response.status) {
        Ok(())
    } else {
        Err(format!(
            "StatusCode: non 2xx status code ({} DELETE {}/api/event-watches?{query})",
            response.status,
            member.console().server
        ))
    }
}
