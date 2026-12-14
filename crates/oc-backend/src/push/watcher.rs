//! The bus watcher that turns session, form and permission events into push deliveries and clears.

use crate::engine::Engine;

use super::delivery::{
    clear, clear_session, deliver, deliver_finished, forget_session, notification_title,
    view_clears,
};
use super::payload::{Notification, permission_data, question_data};

pub fn install_watcher(engine: &std::sync::Arc<Engine>) {
    let weak = std::sync::Arc::downgrade(engine);
    let mut events = engine.app.bus.subscribe();
    tokio::spawn(async move {
        use std::collections::{HashMap, HashSet};
        let mut stepped = HashSet::<String>::new();
        let mut asking = HashMap::<String, HashSet<String>>::new();
        loop {
            let event = match events.recv().await {
                Ok(event) => event,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            };
            let Some(engine) = weak.upgrade() else { break };
            match event.kind.as_str() {
                "form.created" => {
                    let form = &event.data["form"];
                    if form["metadata"]["kind"] != "question" {
                        continue;
                    }
                    let Some(session_id) = form["sessionID"].as_str() else {
                        continue;
                    };
                    let Some((top_id, title, directory)) = notification_title(&engine, session_id)
                    else {
                        continue;
                    };
                    let field = &form["fields"][0];
                    let body = field["description"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .or_else(|| field["title"].as_str())
                        .or_else(|| form["title"].as_str())
                        .unwrap_or_default();
                    let notification = Notification {
                        id: form["id"].as_str().unwrap_or_default().to_string(),
                        kind: "form".into(),
                        session_id: top_id,
                        directory,
                        time: event.created,
                        title,
                        body: body.to_string(),
                        data: question_data(form, session_id),
                        attention: true,
                    };
                    deliver(&engine, notification).await;
                }
                "permission.asked" => {
                    let Some(session_id) = event.data["sessionID"].as_str() else {
                        continue;
                    };
                    let Some((top_id, title, directory)) = notification_title(&engine, session_id)
                    else {
                        continue;
                    };
                    let request_id = event.data["id"].as_str().unwrap_or_default().to_string();
                    asking
                        .entry(session_id.to_string())
                        .or_default()
                        .insert(request_id.clone());
                    let action = event.data["action"].as_str().unwrap_or_default();
                    let notification = Notification {
                        id: request_id.clone(),
                        kind: "permission".into(),
                        session_id: top_id,
                        directory,
                        time: event.created,
                        title,
                        body: format!("Needs permission: {action}"),
                        data: permission_data(&event.data, session_id, &request_id),
                        attention: true,
                    };
                    deliver(&engine, notification).await;
                }
                "session.step.started" => {
                    if let Some(id) = event.data["sessionID"].as_str() {
                        stepped.insert(id.to_string());
                    }
                }
                "session.execution.succeeded"
                | "session.execution.failed"
                | "session.execution.interrupted" => {
                    let Some(id) = event.data["sessionID"].as_str() else {
                        continue;
                    };
                    let ran = stepped.remove(id);
                    let unanswered = asking
                        .remove(id)
                        .unwrap_or_default()
                        .into_iter()
                        .collect::<Vec<_>>();
                    if event.kind == "session.execution.interrupted"
                        || (event.kind == "session.execution.succeeded" && !ran)
                    {
                        clear(&engine, &unanswered, event.created).await;
                        continue;
                    }
                    clear(&engine, &unanswered, event.created).await;
                    let outcome = if event.kind == "session.execution.succeeded" {
                        "succeeded"
                    } else {
                        "failed"
                    };
                    let error = serde_json::from_value(event.data["error"].clone()).ok();
                    let idle_message_id = oc_schema::id::message_from_event(&event.id);
                    if let Some(notification) = deliver_finished(
                        &engine,
                        id,
                        outcome,
                        event.created,
                        &idle_message_id,
                        ran,
                        error.as_ref(),
                    ) {
                        deliver(&engine, notification).await;
                    }
                }
                "permission.replied" => {
                    if let Some(session_id) = event.data["sessionID"].as_str()
                        && let Some(ids) = asking.get_mut(session_id)
                    {
                        ids.remove(event.data["requestID"].as_str().unwrap_or_default());
                    }
                    if let Some(id) = event.data["requestID"].as_str() {
                        clear(&engine, &[id.to_string()], event.created).await;
                    }
                }
                "form.replied" | "form.cancelled" => {
                    if let Some(id) = event.data["id"].as_str() {
                        clear(&engine, &[id.to_string()], event.created).await;
                    }
                }
                "session.inbox.enqueued" if event.data["item"]["type"] == "user" => {
                    if let Some(id) = event.data["sessionID"].as_str() {
                        clear(&engine, &[id.to_string()], event.created).await;
                    }
                }
                "session.viewed" => {
                    let idle = event.data["idle"].as_u64().unwrap_or(event.created);
                    if view_clears(event.created, idle)
                        && let Some(id) = event.data["sessionID"].as_str()
                    {
                        clear(&engine, &[id.to_string()], event.created).await;
                    }
                }
                "session.archived" => {
                    if let Some(id) = event.data["sessionID"].as_str() {
                        clear_session(&engine, id, event.created).await;
                    }
                }
                "session.deleted" => {
                    if let Some(id) = event.data["sessionID"].as_str() {
                        stepped.remove(id);
                        asking.remove(id);
                        clear_session(&engine, id, event.created).await;
                        forget_session(&engine, id);
                    }
                }
                _ => {}
            }
        }
    });
}
