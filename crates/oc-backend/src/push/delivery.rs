//! Delivery and clearing: fan-out to registered devices, clear messages, session forgetting and
//! finished-turn notifications.

use oc_schema::message::{AssistantContent, Message};
use oc_server::generated::*;
use serde_json::json;

use crate::engine::Engine;

use super::payload::{Notification, enabled_level, merge_sent_devices, notification_message};
use super::relay::push_one;
use super::{DEVICE_PREFIX, SESSION_PREFIX, Stored, info, now, scan};

pub(super) async fn deliver(engine: &Engine, notification: Notification) {
    let targets = match info(engine) {
        Ok(info) => info,
        Err(error) => {
            tracing::warn!(%error, "could not load push targets");
            return;
        }
    };
    if targets.settings.paused {
        return;
    }
    let stored_devices = match scan(engine, DEVICE_PREFIX) {
        Ok(rows) => rows
            .into_iter()
            .filter_map(|(_, value)| serde_json::from_value::<Stored>(value).ok())
            .collect::<Vec<_>>(),
        Err(error) => {
            tracing::warn!(%error, "could not load push targets");
            return;
        }
    };
    let devices = stored_devices
        .into_iter()
        .filter(|device| {
            if device.expires_at <= now() || device.paused {
                return false;
            }
            match enabled_level(device, &targets.sessions, &notification.session_id) {
                PushLevel::None => false,
                PushLevel::Attention => notification.attention,
                PushLevel::All => true,
            }
        })
        .collect::<Vec<_>>();
    if devices.is_empty() {
        return;
    }
    let sent_key = format!("push:sent:{}", notification.id);
    let previous = engine.app.db.kv_get(&sent_key).ok().flatten();
    let current = devices
        .iter()
        .map(|device| device.id.clone())
        .collect::<Vec<_>>();
    let ids = merge_sent_devices(previous.as_ref(), &current);
    if let Err(error) = engine.app.db.kv_set(
        &sent_key,
        &json!({"sessionID":notification.session_id,"devices":ids}),
    ) {
        tracing::warn!(%error, "failed to record push notification targets");
        return;
    }
    let text = notification_message(&notification);
    futures::future::join_all(
        devices
            .iter()
            .map(|device| push_one(engine, device, &text, false)),
    )
    .await;
}

pub(super) fn clear_message(id: &str, time: u64) -> String {
    json!({"v":1,"type":"clear","ids":[id],"time":time}).to_string()
}

pub(super) async fn clear(engine: &Engine, ids: &[String], time: u64) {
    let mut clear_to = Vec::new();
    for id in ids {
        let key = format!("push:sent:{id}");
        let sent = engine.app.db.kv_get(&key).ok().flatten();
        let _ = engine.app.db.kv_remove(&key);
        if let Some(sent) = sent {
            let devices = sent
                .get("devices")
                .and_then(serde_json::Value::as_array)
                .cloned()
                .unwrap_or_default();
            for device in devices
                .into_iter()
                .filter_map(|value| value.as_str().map(str::to_string))
            {
                clear_to.push((device, id.clone()));
            }
        }
    }
    let devices = scan(engine, DEVICE_PREFIX)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(_, value)| serde_json::from_value::<Stored>(value).ok())
        .collect::<Vec<_>>();
    let messages = clear_to
        .into_iter()
        .filter_map(|(device_id, id)| {
            devices
                .iter()
                .find(|device| device.id == device_id)
                .map(|device| (device, clear_message(&id, time)))
        })
        .collect::<Vec<_>>();
    futures::future::join_all(
        messages
            .iter()
            .map(|(device, text)| push_one(engine, device, text, true)),
    )
    .await;
}

pub(super) async fn clear_session(engine: &Engine, session_id: &str, time: u64) {
    let ids = scan(engine, "push:sent:")
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(key, value)| {
            (value.get("sessionID").and_then(serde_json::Value::as_str) == Some(session_id))
                .then(|| key["push:sent:".len()..].to_string())
        })
        .collect::<Vec<_>>();
    clear(engine, &ids, time).await;
}

pub(super) fn forget_session(engine: &Engine, session_id: &str) {
    let _lock = engine.push_lock.lock();
    let _ = engine
        .app
        .db
        .kv_remove(&format!("{SESSION_PREFIX}{session_id}"));
    let Ok(rows) = scan(engine, DEVICE_PREFIX) else {
        return;
    };
    for (key, value) in rows {
        let Ok(mut device) = serde_json::from_value::<Stored>(value) else {
            continue;
        };
        if device.sessions.shift_remove(session_id).is_some() {
            let _ = engine
                .app
                .db
                .kv_set(&key, &serde_json::to_value(device).unwrap_or_default());
        }
    }
}

fn top_level(engine: &Engine, session_id: &str) -> Option<oc_schema::types::SessionInfo> {
    let mut session = engine.app.db.session_get(session_id).ok().flatten()?;
    while let Some(parent) = session.parent_id.as_deref() {
        session = engine.app.db.session_get(parent).ok().flatten()?;
    }
    Some(session)
}

pub(super) fn notification_title(
    engine: &Engine,
    session_id: &str,
) -> Option<(String, String, String)> {
    let session = top_level(engine, session_id)?;
    Some((
        session.id,
        session
            .title
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| "OpenCode".to_string()),
        session.location.directory,
    ))
}

pub(super) fn deliver_finished(
    engine: &Engine,
    session_id: &str,
    outcome: &str,
    time: u64,
    idle_message_id: &str,
    ran: bool,
    error: Option<&oc_schema::types::SessionError>,
) -> Option<Notification> {
    let (top_id, title, directory) = notification_title(engine, session_id)?;
    if top_id != session_id {
        return None;
    }
    let active = engine
        .app
        .coordinator
        .get()
        .map(|c| c.active())
        .unwrap_or_default();
    let running = oc_core::job::outstanding(&engine.app, session_id, &active);
    if outcome == "succeeded"
        && running
            .iter()
            .any(|job| job["kind"] == "subagent" && job["sessionID"] == session_id)
    {
        return None;
    }
    let last = ran
        .then(|| engine.app.db.session_messages(session_id).ok())
        .flatten()
        .and_then(|messages| {
            messages
                .into_iter()
                .rev()
                .find_map(|(_, message)| match message {
                    Message::Assistant(message) => Some(message),
                    _ => None,
                })
        });
    let text: String = last
        .as_ref()
        .map(|message| {
            message
                .content
                .iter()
                .filter_map(|part| match part {
                    AssistantContent::Text { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
                .chars()
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .take(500)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect()
        })
        .unwrap_or_default();
    let mut data = json!({"outcome":outcome, "idleMessageID":idle_message_id});
    if let Some(message) = last {
        data["messageID"] = json!(message.id);
    }
    if !text.is_empty() {
        data["text"] = json!(text);
    }
    if let Some(error) = error {
        let mut detail = json!({"type":error.kind});
        if !error.message.is_empty() {
            detail["message"] = json!(error.message);
        }
        if let Some(status) = error.status {
            detail["status"] = json!(status);
        }
        if let Some(retry_after_ms) = error.retry_after_ms {
            detail["retryAfterMs"] = json!(retry_after_ms);
        }
        data["error"] = detail;
    }
    if !running.is_empty() {
        let mut counts = serde_json::Map::new();
        for job in &running {
            if let Some(kind) = job["kind"].as_str() {
                let count = counts.get(kind).and_then(|v| v.as_u64()).unwrap_or(0) + 1;
                counts.insert(kind.to_string(), json!(count));
            }
        }
        data["background"] = json!(counts);
    }
    Some(Notification {
        id: session_id.to_string(),
        kind: "turn".into(),
        session_id: session_id.into(),
        directory,
        time,
        title,
        body: if outcome == "succeeded" {
            "Finished"
        } else {
            "Failed"
        }
        .into(),
        data,
        attention: false,
    })
}

/// A view only counts as seeing a finished turn at least five seconds after idle.
pub(super) fn view_clears(created: u64, idle: u64) -> bool {
    created.saturating_sub(idle) >= 5_000
}
