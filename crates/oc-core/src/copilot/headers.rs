//! Headers and metadata for Copilot model requests.

use indexmap::IndexMap;
use oc_ai::catalog::copilot::API_VERSION;
use oc_ai::route::transport::WireRequest;
use serde_json::Value;

use crate::plugin_request::Kind;

/// `interactionType`: the Copilot client's `X-Interaction-Type` vocabulary.
pub fn interaction_type(kind: Kind, child: bool) -> &'static str {
    match kind {
        Kind::Title => "conversation-background",
        Kind::Compaction => "conversation-compaction",
        _ if child => "conversation-subagent",
        _ => "conversation-agent",
    }
}

/// The `session.model.request` hook on the request headers. The session's identity comes from the
/// headers the request was assembled with (`x-opencode-parent-session-id`, `x-session-affinity`).
/// `session_token`: the session's Auto pick token when the request is for the picked model.
pub fn model_request_headers(
    headers: &mut IndexMap<String, String>,
    kind: Kind,
    session_id: &str,
    session_token: Option<String>,
) {
    let child = headers.contains_key("x-opencode-parent-session-id");
    let affinity = headers
        .get("x-session-affinity")
        .cloned()
        .unwrap_or_else(|| session_id.to_string());
    let interaction = interaction_type(kind, child);
    headers.insert("X-Interaction-Type".into(), interaction.into());
    headers.insert("X-Interaction-Id".into(), affinity);
    if interaction != "conversation-agent" {
        headers.insert("x-initiator".into(), "agent".into());
    }
    if let Some(token) = session_token {
        headers.insert("Copilot-Session-Token".into(), token);
    }
}

/// `requestMetadata`: whether the request continues an agent turn and whether it carries images.
pub fn request_metadata(url: &str, body: Option<&Value>) -> (bool, bool) {
    let record = |v: &Value| v.is_object();
    let Some(body) = body.filter(|b| record(b)) else {
        return (false, false);
    };
    let typed = |part: &Value, kind: &str| {
        part.is_object() && part.get("type").and_then(Value::as_str) == Some(kind)
    };
    let user = |last: Option<&Value>| {
        last.is_some_and(|l| record(l) && l.get("role").and_then(Value::as_str) == Some("user"))
    };
    let content = |item: &Value| {
        item.get("content")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    if let Some(input) = body.get("input").and_then(Value::as_array) {
        let agent = !user(input.last());
        // Tool results carry their images in `output`, user messages in `content`.
        let parts = |item: &Value, key: &str| {
            item.get(key)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };
        let vision = input.iter().any(|item| {
            record(item)
                && ["content", "output"]
                    .iter()
                    .any(|key| parts(item, key).iter().any(|p| typed(p, "input_image")))
        });
        return (agent, vision);
    }
    let Some(messages) = body.get("messages").and_then(Value::as_array) else {
        return (false, false);
    };
    let last = messages.last();
    if url.contains("completions") {
        // Chat Completions moves tool-result images into a user message after the tool messages.
        let previous = messages.len().checked_sub(2).and_then(|i| messages.get(i));
        let agent = !user(last)
            || previous.is_some_and(|p| {
                record(p) && p.get("role").and_then(Value::as_str) == Some("tool")
            });
        let vision = messages
            .iter()
            .any(|m| record(m) && content(m).iter().any(|p| typed(p, "image_url")));
        return (agent, vision);
    }
    let last_content = last.filter(|l| record(l)).map(content).unwrap_or_default();
    let agent = !user(last)
        || !last_content
            .iter()
            .any(|p| p.is_object() && p.get("type").and_then(Value::as_str) != Some("tool_result"));
    let vision = messages.iter().any(|m| {
        record(m)
            && content(m).iter().any(|p| {
                typed(p, "image")
                    || (typed(p, "tool_result")
                        && p.get("content")
                            .and_then(Value::as_array)
                            .is_some_and(|nested| nested.iter().any(|n| typed(n, "image"))))
            })
    });
    (agent, vision)
}

/// The `session.http.request` hook: the Messages route sends the token as `x-api-key`, the OpenAI routes as a
/// bearer token; either becomes the bearer token, with the Copilot headers (`applyHeaders`).
pub fn http_request(request: &mut WireRequest, user_agent: &str) {
    let headers = &mut request.headers;
    let header = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    };
    let bearer = |value: String| {
        let lower = value.to_ascii_lowercase();
        match lower.strip_prefix("bearer") {
            Some(rest) if rest.starts_with(char::is_whitespace) => {
                value[6..].trim_start().to_string()
            }
            _ => value,
        }
    };
    let Some(token) = header("x-api-key")
        .or_else(|| header("authorization").map(bearer))
        .filter(|t| !t.is_empty())
    else {
        return;
    };
    let body = request
        .body
        .as_deref()
        .and_then(|b| serde_json::from_str::<Value>(b).ok());
    let (agent, vision) = request_metadata(&request.url, body.as_ref());
    let set = |headers: &mut IndexMap<String, String>, name: &str, value: &str| {
        let existing = headers
            .keys()
            .find(|k| k.eq_ignore_ascii_case(name))
            .cloned();
        match existing {
            Some(key) => {
                headers.insert(key, value.to_string());
            }
            None => {
                headers.insert(name.to_string(), value.to_string());
            }
        }
    };
    headers.retain(|k, _| {
        !k.eq_ignore_ascii_case("authorization") && !k.eq_ignore_ascii_case("x-api-key")
    });
    set(headers, "authorization", &format!("Bearer {token}"));
    set(headers, "user-agent", user_agent);
    set(headers, "openai-intent", "conversation-edits");
    set(headers, "x-github-api-version", API_VERSION);
    // The step may already have declared itself agent-initiated; the body only escalates.
    if agent {
        set(headers, "x-initiator", "agent");
    } else if !headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("x-initiator"))
    {
        set(headers, "x-initiator", "user");
    }
    if vision {
        set(headers, "copilot-vision-request", "true");
    }
}
