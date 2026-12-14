//! Account endpoints, model lists, auto-route decoding, and the utility-model title hook.

use std::sync::Arc;
use std::time::Duration;

use indexmap::IndexMap;
use oc_ai::catalog::copilot::{API_VERSION, Snapshot, UTILITY_TITLE_MODELS, decode_snapshot};
use oc_ai::credentials::flows::copilot::USER_API_VERSION;
use oc_ai::types::{ContentPart, Message, SystemPart};
use serde_json::{Value, json};

use super::Copilot;
use crate::shared_cache::LoadError;

/// Effect's trace propagation headers (`b3`, `traceparent`), which the plugin's HTTP client sends like every
/// traced client.
pub(super) fn trace_headers() -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    for (name, value) in oc_util::trace::headers() {
        if let Ok(value) = reqwest::header::HeaderValue::from_str(&value) {
            headers.insert(name, value);
        }
    }
    headers
}

/// `AutoRoute`: `{session_token, expires_at, selected_model: {id}}`.
pub(super) fn decode_auto_route(value: &Value) -> Option<(String, f64, String)> {
    let token = value.get("session_token")?.as_str()?.to_string();
    let expires = value.get("expires_at")?.as_f64()?;
    let selected = value
        .get("selected_model")?
        .as_object()?
        .get("id")?
        .as_str()?
        .to_string();
    Some((token, expires, selected))
}

/// `modelsKey`: the connection, base URL and a fingerprint of the provider headers.
pub(super) fn models_key(
    connection: &str,
    url: &str,
    headers: &IndexMap<String, String>,
) -> String {
    // `JSON.stringify(Object.entries(headers).toSorted())`: entries sort by their `key,value` string.
    let mut entries: Vec<(&String, &String)> = headers.iter().collect();
    entries.sort_by(|a, b| {
        let key =
            |(k, v): &(&String, &String)| format!("{k},{v}").encode_utf16().collect::<Vec<u16>>();
        key(a).cmp(&key(b))
    });
    let json = serde_json::to_string(
        &entries
            .iter()
            .map(|(k, v)| json!([k, v]))
            .collect::<Vec<_>>(),
    )
    .unwrap_or_default();
    format!(
        "github-copilot:{connection}:{url}:{}",
        crate::shared_cache::fingerprint(&json)
    )
}

/// The account's Copilot API endpoint from `/copilot_internal/user` (5 s), without trailing slashes.
pub(super) async fn account_endpoint(
    http: reqwest::Client,
    url: String,
    token: String,
    user_agent: String,
) -> Result<Option<String>, LoadError> {
    let exchange = async {
        let response = http
            .get(&url)
            .header("Accept", "application/json")
            .header("Authorization", format!("Bearer {token}"))
            .header("User-Agent", user_agent)
            .header("X-GitHub-Api-Version", USER_API_VERSION)
            .headers(trace_headers())
            .send()
            .await
            .map_err(|e| LoadError::request(&e))?;
        if !response.status().is_success() {
            return Err(LoadError::status(response.status().as_u16()));
        }
        let user: Value = response
            .json()
            .await
            .map_err(|e| LoadError::new(e.to_string(), false))?;
        decode_user_endpoint(&user)
            .ok_or_else(|| LoadError::new("Expected the Copilot user", false))
    };
    tokio::time::timeout(Duration::from_secs(5), exchange)
        .await
        .map_err(|_| LoadError::new("TimeoutError", true))?
}

/// The `User` schema's `endpoints.api` (a mistyped field rejects the body), trailing slashes removed.
pub(super) fn decode_user_endpoint(user: &Value) -> Option<Option<String>> {
    let user = user.as_object()?;
    if !user.get("chat_enabled").is_none_or(Value::is_boolean)
        || !user
            .get("can_signup_for_limited")
            .is_none_or(Value::is_boolean)
    {
        return None;
    }
    let api = match user.get("endpoints") {
        None => None,
        Some(Value::Object(endpoints)) => match endpoints.get("api") {
            None => None,
            Some(Value::String(api)) => Some(api.trim_end_matches('/').to_string()),
            Some(_) => return None,
        },
        Some(_) => return None,
    };
    Some(api)
}

/// `CopilotModels.load`: `GET <base>/models` (5 s timeout).
pub(super) async fn fetch_models(
    http: reqwest::Client,
    base_url: String,
    provider_headers: IndexMap<String, String>,
    token: String,
    user_agent: String,
) -> Result<Arc<Snapshot>, LoadError> {
    // `{...provider?.headers, Authorization, "User-Agent", "X-GitHub-Api-Version"}`.
    let mut headers = provider_headers;
    headers.insert("Authorization".into(), format!("Bearer {token}"));
    headers.insert("User-Agent".into(), user_agent);
    headers.insert("X-GitHub-Api-Version".into(), API_VERSION.into());
    let exchange = async {
        let mut request = http.get(format!("{base_url}/models"));
        for (name, value) in &headers {
            request = request.header(name.as_str(), value.as_str());
        }
        let response = request
            .headers(trace_headers())
            .send()
            .await
            .map_err(|e| LoadError::request(&e))?;
        if !response.status().is_success() {
            return Err(LoadError::status(response.status().as_u16()));
        }
        let body: Value = response
            .json()
            .await
            .map_err(|e| LoadError::new(e.to_string(), false))?;
        decode_snapshot(&body)
            .map(Arc::new)
            .map_err(|e| LoadError::new(e, false))
    };
    tokio::time::timeout(Duration::from_secs(5), exchange)
        .await
        .map_err(|_| LoadError::new("TimeoutError", true))?
}

impl Copilot {
    /// The `session.title` hook: a title from the account's utility model, or `None` (the normal
    /// title request then runs). `agent_model`: the title agent configures its own model.
    pub async fn utility_title(
        &self,
        key: &str,
        session_id: &str,
        agent_model: bool,
        system: &[SystemPart],
        messages: &[Message],
        max_tokens: Option<u64>,
    ) -> Option<String> {
        let state = self.state(key);
        let (Some(base_url), Some(token), Some(models)) =
            (state.base_url, state.token, state.models)
        else {
            return None;
        };
        if agent_model {
            return None;
        }
        let model = UTILITY_TITLE_MODELS
            .iter()
            .find(|id| models.contains_key(**id))?;
        match self
            .send_utility_title(
                &base_url, &token, model, session_id, system, messages, max_tokens,
            )
            .await
        {
            Ok(title) => Some(title),
            Err(cause) => {
                tracing::debug!(model, %cause, "Copilot utility title failed");
                None
            }
        }
    }

    // reason: each parameter is an independent input; a parameter struct would only rename them.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn send_utility_title(
        &self,
        base_url: &str,
        token: &str,
        model: &str,
        session_id: &str,
        system: &[SystemPart],
        messages: &[Message],
        max_tokens: Option<u64>,
    ) -> Result<String, String> {
        let text = |parts: &mut dyn Iterator<Item = Option<&str>>| {
            parts.flatten().collect::<Vec<_>>().join("\n")
        };
        let mut wire = vec![];
        if !system.is_empty() {
            let content = text(
                &mut system
                    .iter()
                    .map(|p| (p.kind == "text").then_some(p.text.as_str())),
            );
            wire.push(json!({"role": "system", "content": content}));
        }
        for message in messages {
            let content = text(&mut message.content.iter().map(|p| match p {
                ContentPart::Text(t) => Some(t.text.as_str()),
                _ => None,
            }));
            wire.push(json!({"role": message.role.as_str(), "content": content}));
        }
        let mut body = json!({"model": model, "messages": wire, "stream": false});
        if let Some(max) = max_tokens {
            body["max_tokens"] = json!(max);
        }
        let request = self
            .http
            .post(format!("{base_url}/chat/completions"))
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .header("User-Agent", self.user_agent.as_str())
            .header("X-GitHub-Api-Version", API_VERSION)
            .header("Openai-Intent", "conversation-edits")
            .header("X-Interaction-Type", "agent-session-name-generation")
            .header("X-Interaction-Id", session_id)
            .header("x-initiator", "agent")
            .body(serde_json::to_string(&body).map_err(|e| e.to_string())?);
        let exchange = async {
            let response = request.send().await.map_err(|e| e.to_string())?;
            if !response.status().is_success() {
                return Err(format!(
                    "Utility title request failed: {}",
                    response.status().as_u16()
                ));
            }
            response.text().await.map_err(|e| e.to_string())
        };
        let text = tokio::time::timeout(Duration::from_secs(20), exchange)
            .await
            .map_err(|_| "timed out".to_string())??;
        let completion: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let choices = completion
            .get("choices")
            .and_then(Value::as_array)
            .ok_or("invalid completion")?;
        // `UtilityCompletion`: every choice needs `message.content` (a string or null).
        for choice in choices {
            match choice.get("message").and_then(|m| m.get("content")) {
                Some(Value::String(_) | Value::Null) => {}
                _ => return Err("invalid completion".into()),
            }
        }
        let title = choices
            .first()
            .and_then(|c| c["message"]["content"].as_str())
            .map(str::trim)
            .unwrap_or_default();
        if title.is_empty() {
            return Err("Utility title response was empty".into());
        }
        Ok(title.to_string())
    }
}
