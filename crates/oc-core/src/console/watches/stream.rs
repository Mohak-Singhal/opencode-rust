//! The leader's watch connection: WebSocket streaming with polling fallback, event decoding, and wakes.

use std::time::Duration;

use serde_json::{Map, Value, json};

use super::{
    ACK_LIMIT, BACKOFF, LEASE_CLOSE_CODE, Member, OPEN_TIMEOUT, OVERSIZED_CLOSE_CODE,
    POLL_RETRY_WEBSOCKET, POLL_WAIT, PROMPT_LIMIT, SILENCE, Synthetic, SyntheticError,
    WINDOW_LIMIT, WINDOW_MS, deleted_key, leader, streak_key,
};
use crate::console::watches::api::{call, cancel_session, js_number};
use crate::console::watches::describe::{sha256, title, wake_text};

// ---- the event connection -----------------------------------------------------------------------

/// Holds the workspace's event connection: WebSocket first, long polls when the upgrade fails, with backoff.
pub(super) async fn run(key: String) {
    let mut failures: u32 = 0;
    loop {
        let Some(outcome) = stream(&key).await else {
            return;
        };
        match outcome {
            Outcome::Lease => {
                failures = 0;
                continue;
            }
            Outcome::Closed => failures = 0,
            Outcome::Refused => match poll(&key).await {
                None => return,
                Some(Polled::Websocket) => {
                    failures = 0;
                    continue;
                }
                Some(Polled::Poll) => failures = 0,
                Some(Polled::Failed) => {}
            },
            Outcome::Failed => {}
        }
        failures += 1;
        let first = BACKOFF
            .lock()
            .get(&key)
            .copied()
            .unwrap_or(Duration::from_secs(1));
        let delay = first
            .saturating_mul(2u32.saturating_pow(failures - 1))
            .min(Duration::from_secs(60).max(first));
        tokio::time::sleep(delay).await;
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Outcome {
    Lease,
    Closed,
    Refused,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Polled {
    Websocket,
    Poll,
    Failed,
}

/// One WebSocket connection, until it closes. `None` when the workspace has no member left.
pub(super) async fn stream(key: &str) -> Option<Outcome> {
    let member = leader(key)?;
    let console = member.console();
    let headers = match (console.headers)().await {
        Ok(headers) => headers,
        Err(_) => return Some(Outcome::Failed),
    };
    let url = format!("{}/api/event-watches/stream", replace_http(&console.server));
    let headers: oc_ai::route::Headers = headers.into_iter().collect();
    let socket =
        match tokio::time::timeout(OPEN_TIMEOUT, oc_ai::route::websocket::open(&url, &headers))
            .await
        {
            Ok(Ok(socket)) => socket,
            _ => return Some(Outcome::Refused),
        };
    let Some(mut messages) = socket.take_messages() else {
        return Some(Outcome::Closed);
    };
    let outcome = loop {
        let message = match tokio::time::timeout(SILENCE, messages.recv()).await {
            // The event stream went silent.
            Err(_) => break Outcome::Closed,
            Ok(None) => break Outcome::Closed,
            Ok(Some(Err(error))) => {
                let code = match &*error.kind {
                    oc_ai::error::ErrorKind::Transport {
                        code: Some(code),
                        phase: Some(phase),
                        ..
                    } if phase == "close" => code.parse::<u16>().ok(),
                    _ => None,
                };
                if code == Some(LEASE_CLOSE_CODE) {
                    break Outcome::Lease;
                }
                if code == Some(OVERSIZED_CLOSE_CODE) {
                    tracing::warn!(
                        "Console closed the event stream: a message this client sent was too long"
                    );
                }
                break Outcome::Closed;
            }
            Ok(Some(Ok(message))) => message,
        };
        let text = match message {
            oc_ai::route::websocket::WsMessage::Text(text) => text,
            oc_ai::route::websocket::WsMessage::Binary(bytes) => {
                String::from_utf8_lossy(&bytes).into_owned()
            }
        };
        let Some(events) = decode_server_message(&text) else {
            tracing::warn!("ignored an event stream message this version can't read");
            continue;
        };
        let Some(leader) = leader(key) else {
            socket.close();
            return None;
        };
        let ids = deliver(&leader, &events).await;
        let mut failed = false;
        for chunk in ids.chunks(ACK_LIMIT) {
            if socket
                .send_text(json!({ "type": "ack", "ids": chunk }).to_string())
                .await
                .is_err()
            {
                failed = true;
                break;
            }
        }
        if failed {
            break Outcome::Closed;
        }
    };
    socket.close();
    Some(outcome)
}

/// `server.replace(/^http/, "ws")`.
pub(super) fn replace_http(server: &str) -> String {
    match server.strip_prefix("http") {
        Some(rest) => format!("ws{rest}"),
        None => server.to_string(),
    }
}

/// Long polls until a request fails, or until it's time to try the WebSocket again. `None` when the workspace has
/// no member left.
pub(super) async fn poll(key: &str) -> Option<Polled> {
    let started = tokio::time::Instant::now();
    let mut cursor: Option<String> = None;
    let mut polled = false;
    loop {
        if polled && started.elapsed() >= POLL_RETRY_WEBSOCKET {
            return Some(Polled::Websocket);
        }
        let member = leader(key)?;
        let path = {
            let mut query = url::form_urlencoded::Serializer::new(String::new());
            query.append_pair("wait", &POLL_WAIT.to_string());
            if let Some(cursor) = &cursor {
                query.append_pair("cursor", cursor);
            }
            format!("/api/event-watches/events?{}", query.finish())
        };
        let page = tokio::time::timeout(Duration::from_secs(POLL_WAIT + 10), async {
            let response = call(&member, reqwest::Method::GET, &path, None)
                .await
                .ok()?;
            if !(200..300).contains(&response.status) {
                return None;
            }
            decode_poll(&serde_json::from_str::<Value>(&response.body).ok()?)
        })
        .await
        .ok()
        .flatten();
        let Some((next, events)) = page else {
            return Some(if polled { Polled::Poll } else { Polled::Failed });
        };
        polled = true;
        let ids = deliver(&member, &events).await;
        for chunk in ids.chunks(ACK_LIMIT) {
            let acked = call(
                &member,
                reqwest::Method::POST,
                "/api/event-watches/ack",
                Some(&json!({ "ids": chunk })),
            )
            .await;
            if !acked.is_ok_and(|r| (200..300).contains(&r.status)) {
                return Some(Polled::Poll);
            }
        }
        // A full page means more is waiting: the next poll after its cursor answers at once.
        cursor = Some(next);
    }
}

// ---- events -------------------------------------------------------------------------------------

/// One event Console delivers.
#[derive(Debug, Clone, PartialEq)]
pub struct WatchEvent {
    pub id: String,
    pub session_id: String,
    pub source: String,
    pub kind: String,
    pub login: String,
    pub bot: bool,
    /// `actor.self`: what the watching member wrote themselves; Consoles that don't send it mean someone else.
    pub own: Option<bool>,
    pub title: String,
    pub body: String,
    pub url: String,
    pub status: Option<String>,
}

pub(super) fn decode_event(value: &Value) -> Option<WatchEvent> {
    let s = |key: &str| value.get(key)?.as_str().map(str::to_string);
    let actor = value.get("actor")?.as_object()?;
    let own = match actor.get("self") {
        None => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return None,
    };
    let status = match value.get("status")? {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        _ => return None,
    };
    s("watchID")?;
    Some(WatchEvent {
        id: s("id")?,
        session_id: s("sessionID")?,
        source: s("source")?,
        kind: s("kind")?,
        login: actor.get("login")?.as_str()?.to_string(),
        bot: actor.get("bot")?.as_bool()?,
        own,
        title: s("title")?,
        body: s("body")?,
        url: s("url")?,
        status,
    })
}

pub(super) fn decode_events(value: &Value) -> Option<Vec<WatchEvent>> {
    value.as_array()?.iter().map(decode_event).collect()
}

/// `{type: "snapshot" | "events", events}`: snapshots may arrive over several frames; each frame is handled on its
/// own, like a live batch.
pub(super) fn decode_server_message(text: &str) -> Option<Vec<WatchEvent>> {
    let value: Value = serde_json::from_str(text).ok()?;
    if !matches!(
        value.get("type").and_then(Value::as_str),
        Some("snapshot" | "events")
    ) {
        return None;
    }
    decode_events(value.get("events")?)
}

/// `{cursor, events}`: the cursor is opaque, sent back exactly as it came. Each answer holds at most 200 events.
pub(super) fn decode_poll(value: &Value) -> Option<(String, Vec<WatchEvent>)> {
    Some((
        value.get("cursor")?.as_str()?.to_string(),
        decode_events(value.get("events")?)?,
    ))
}

/// Wakes each session of a batch, in the order its first event came; the IDs to acknowledge.
pub(super) async fn deliver(member: &Member, events: &[WatchEvent]) -> Vec<String> {
    let mut groups: Vec<(String, Vec<WatchEvent>)> = Vec::new();
    for event in events {
        match groups.iter_mut().find(|(id, _)| *id == event.session_id) {
            Some((_, batch)) => batch.push(event.clone()),
            None => groups.push((event.session_id.clone(), vec![event.clone()])),
        }
    }
    let mut acked = Vec::new();
    for (session_id, batch) in groups {
        match wake(member, &session_id, &batch).await {
            Ok(ids) => acked.extend(ids),
            Err(cause) => {
                tracing::warn!(session_id = %session_id, cause = %cause, "failed to wake a session for watched events")
            }
        }
    }
    acked
}

/// The stored wakes since the prompt and their times; a count stored before the window reads as none.
pub(super) fn decode_wakes(value: Option<Value>) -> Option<(f64, Vec<f64>)> {
    let value = value?;
    let count = value.get("count")?.as_f64()?;
    let at = value
        .get("at")?
        .as_array()?
        .iter()
        .map(Value::as_f64)
        .collect::<Option<Vec<f64>>>()?;
    Some((count, at))
}

pub(super) async fn wake(
    member: &Member,
    session_id: &str,
    events: &[WatchEvent],
) -> Result<Vec<String>, String> {
    let host = &member.host;
    let ids: Vec<String> = events.iter().map(|e| e.id.clone()).collect();
    if !host.session_exists(session_id).await? {
        // A session that never lived here belongs to the member's other machine, which acknowledges its events.
        if host.storage_get(&deleted_key(session_id)).is_none() {
            return Ok(vec![]);
        }
        let _ = cancel_session(member, session_id).await;
        return Ok(ids);
    }
    let now = host.now() as f64;
    // The member's own words count from zero, as a prompt does.
    let own = events.iter().any(|e| e.own == Some(true) && !e.bot);
    let kept = if own {
        None
    } else {
        decode_wakes(host.storage_get(&streak_key(session_id)))
    };
    let recent: Vec<f64> = kept
        .as_ref()
        .map(|(_, at)| {
            at.iter()
                .copied()
                .filter(|at| now - at < WINDOW_MS as f64)
                .collect()
        })
        .unwrap_or_default();
    let count = kept.as_ref().map(|(count, _)| *count).unwrap_or(0.0);
    // CI runs pace themselves, so their updates count toward 20 since the prompt but not the 10-minute window.
    let ci = events
        .iter()
        .all(|e| e.kind == "workflow_run" || e.kind == "workflow_job");
    let resume = (ci || recent.len() < WINDOW_LIMIT) && count < PROMPT_LIMIT;
    let paused =
        !resume || (!ci && recent.len() + 1 >= WINDOW_LIMIT) || count + 1.0 >= PROMPT_LIMIT;
    let description = if events.len() == 1 {
        title(&events[0])
    } else {
        format!("{} and {} more", title(&events[0]), events.len() - 1)
    };
    let mut metadata = Map::new();
    metadata.insert("source".into(), json!("console.watch"));
    metadata.insert("events".into(), json!(ids));
    // The same events delivered again, after a lost acknowledgement, conflict with the message they already made:
    // they were delivered, so they're acknowledged without another wake.
    let delivered = match host
        .synthetic(Synthetic {
            session_id: session_id.to_string(),
            id: format!("msg_watch_{}", &sha256(&ids.join(","))[..26]),
            text: wake_text(events),
            description: Some(format!(
                "{description}{}",
                if paused {
                    " (further updates wait for your next prompt)"
                } else {
                    ""
                }
            )),
            metadata,
            resume: Some(resume),
        })
        .await
    {
        Ok(()) => true,
        Err(SyntheticError::Conflict) => false,
        Err(SyntheticError::Other(cause)) => return Err(cause),
    };
    if delivered && resume {
        let mut at = recent;
        if !ci {
            at.push(now);
        }
        host.storage_set(&streak_key(session_id), json!({ "count": count + 1.0, "at": at.iter().map(|v| js_number(*v)).collect::<Vec<_>>() }));
    }
    Ok(ids)
}
