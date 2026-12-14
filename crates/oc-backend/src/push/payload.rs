//! Notification payload shaping: question/permission data, relay size limits and truncation, the
//! notification message text, and sent-target bookkeeping.

use indexmap::IndexMap;
use oc_server::generated::*;
use serde_json::json;

use super::Stored;

#[derive(Debug, Clone)]
pub(super) struct Notification {
    pub(super) id: String,
    pub(super) kind: String,
    pub(super) session_id: String,
    pub(super) directory: String,
    pub(super) time: u64,
    pub(super) title: String,
    pub(super) body: String,
    pub(super) data: serde_json::Value,
    pub(super) attention: bool,
}

pub(super) fn question_data(form: &serde_json::Value, reply_session_id: &str) -> serde_json::Value {
    let fields = form["fields"].as_array().cloned().unwrap_or_default();
    let first = fields.first();
    let choices =
        first.is_some_and(|field| matches!(field["type"].as_str(), Some("string" | "multiselect")));
    let mut payload = json!({
        "formID": form["id"],
        "replySessionID": reply_session_id,
        "kind": form["metadata"]["kind"],
        "fieldCount": fields.len(),
    });
    if choices && fields.len() == 1 {
        payload["inlineReply"] = json!(true);
    }
    if let (Some(message_id), Some(id)) = (
        form["metadata"]["tool"]["messageID"].as_str(),
        form["metadata"]["tool"]["id"].as_str(),
    ) {
        payload["source"] = json!({"type":"tool","messageID":message_id,"id":id});
    }
    let field_payloads = first
        .into_iter()
        .map(|field| {
            let mut value = json!({"key":field["key"],"type":field["type"]});
            for key in ["title", "description"] {
                if let Some(text) = field[key].as_str().filter(|text| !text.is_empty()) {
                    value[key] = json!(text);
                }
            }
            if choices && field["custom"].as_bool() == Some(true) {
                value["custom"] = json!(true);
            }
            if choices
                && let Some(options) = field["options"]
                    .as_array()
                    .filter(|options| !options.is_empty())
            {
                value["options"] = serde_json::Value::Array(
                    options
                        .iter()
                        .map(|option| {
                            let label = option["label"].as_str().unwrap_or_default();
                            let mut choice = json!({"label":label});
                            if let Some(option_value) =
                                option["value"].as_str().filter(|value| *value != label)
                            {
                                choice["value"] = json!(option_value);
                            }
                            if let Some(description) = option["description"]
                                .as_str()
                                .filter(|text| !text.is_empty())
                            {
                                choice["description"] = json!(description);
                            }
                            choice
                        })
                        .collect(),
                );
            }
            value
        })
        .collect::<Vec<_>>();
    payload["fields"] = json!(field_payloads);
    payload
}

pub(super) fn permission_data(
    request: &serde_json::Value,
    session_id: &str,
    request_id: &str,
) -> serde_json::Value {
    let mut payload = json!({
        "requestID":request_id,
        "replySessionID":session_id,
        "action":request["action"],
        "resources":request["resources"],
        "decisions": if request["save"].as_array().is_some_and(|save| !save.is_empty()) { json!(["once","always","reject"]) } else { json!(["once","reject"]) },
    });
    if request["save"]
        .as_array()
        .is_some_and(|save| !save.is_empty())
    {
        payload["save"] = request["save"].clone();
    }
    for key in ["message", "source"] {
        if !request[key].is_null() {
            payload[key] = request[key].clone();
        }
    }
    payload
}

fn notification_json(notification: &Notification, body: &str, data: &serde_json::Value) -> String {
    let mut value = json!({
        "v": 1,
        "type": notification.kind,
        "id": notification.id,
        "time": notification.time,
        "sessionID": notification.session_id,
        "directory": notification.directory,
        "title": notification.title,
        "body": body,
        "data": data,
    });
    if notification.attention {
        value["attention"] = json!(true);
    }
    value.to_string()
}

fn shorten(text: &str, bytes: usize) -> Option<String> {
    let mut chars = text.chars().collect::<Vec<_>>();
    let mut dropped = 0usize;
    while !chars.is_empty() && dropped < bytes.saturating_add(3) {
        let ch = chars
            .pop()
            .expect("loop condition checked chars is non-empty");
        let quoted_len =
            serde_json::to_string(&ch.to_string()).map_or(ch.len_utf8() + 2, |quoted| quoted.len());
        dropped = dropped.saturating_add(quoted_len.saturating_sub(2));
    }
    (!chars.is_empty()).then(|| format!("{}…", chars.into_iter().collect::<String>()))
}

fn data_over(notification: &Notification, body: &str, data: &serde_json::Value) -> usize {
    notification_json(notification, body, data)
        .len()
        .saturating_sub(2600)
}

pub(super) fn notification_message(notification: &Notification) -> String {
    const LIMIT: usize = 2600;
    let body = notification.body.chars().take(199).collect::<String>();
    let body = if notification.body.chars().count() > 199 {
        format!("{body}…")
    } else {
        body
    };
    let whole = notification_json(notification, &body, &notification.data);
    if whole.len() <= LIMIT {
        return whole;
    }
    let mut data = notification.data.clone();

    if data["inlineReply"].as_bool() == Some(true) {
        data.as_object_mut().map(|map| map.remove("inlineReply"));
        data["truncated"] = json!(true);
    }
    if data.get("text").is_some() {
        data.as_object_mut().map(|map| map.remove("text"));
        data["truncated"] = json!(true);
    }
    if let Some(message) = data["error"]["message"].as_str().map(str::to_string) {
        data["truncated"] = json!(true);
        let over = data_over(notification, &body, &data);
        if let Some(shortened) = shorten(&message, over) {
            data["error"]["message"] = json!(shortened);
        } else if let Some(error) = data["error"].as_object_mut() {
            error.remove("message");
        }
    }

    if let Some(resources) = notification
        .data
        .get("resources")
        .and_then(serde_json::Value::as_array)
    {
        let mut kept = Vec::new();
        for resource in resources {
            let mut next = kept.clone();
            next.push(resource.clone());
            data["resources"] = json!(next);
            if next.len() < resources.len() {
                data["resourceCount"] = json!(resources.len());
            } else if let Some(object) = data.as_object_mut() {
                object.remove("resourceCount");
            }
            data["truncated"] = json!(true);
            let over = data_over(notification, &body, &data);
            if over > 0 {
                if let Some(resource) = resource.as_str()
                    && let Some(shortened) = shorten(resource, over)
                {
                    kept.push(json!(shortened));
                }
                break;
            }
            kept.push(resource.clone());
        }
        data["resources"] = json!(kept);
        if kept.len() < resources.len() {
            data["resourceCount"] = json!(resources.len());
        } else if let Some(object) = data.as_object_mut() {
            object.remove("resourceCount");
        }
        data["truncated"] = json!(true);
    }

    if data_over(notification, &body, &data) > 0 {
        let changed = data
            .get_mut("fields")
            .and_then(serde_json::Value::as_array_mut)
            .and_then(|fields| fields.first_mut())
            .and_then(|field| field.get_mut("options"))
            .and_then(serde_json::Value::as_array_mut)
            .map(|options| {
                let mut changed = false;
                for option in options {
                    if option.get("description").is_some() {
                        option.as_object_mut().map(|map| map.remove("description"));
                        changed = true;
                    }
                }
                changed
            })
            .unwrap_or(false);
        if changed {
            data["truncated"] = json!(true);
        }
    }

    if data_over(notification, &body, &data) > 0 {
        let description = data
            .get("fields")
            .and_then(serde_json::Value::as_array)
            .and_then(|fields| fields.first())
            .and_then(|field| field.get("description"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        if let Some(description) = description {
            data["truncated"] = json!(true);
            let over = data_over(notification, &body, &data);
            if let Some(shortened) = shorten(&description, over) {
                if let Some(field) = data
                    .get_mut("fields")
                    .and_then(serde_json::Value::as_array_mut)
                    .and_then(|fields| fields.first_mut())
                {
                    field["description"] = json!(shortened);
                }
            } else if let Some(field) = data
                .get_mut("fields")
                .and_then(serde_json::Value::as_array_mut)
                .and_then(|fields| fields.first_mut())
                .and_then(serde_json::Value::as_object_mut)
            {
                field.remove("description");
            }
        }
    }

    if data_over(notification, &body, &data) == 0 {
        return notification_json(notification, &body, &data);
    }

    let mut compact = serde_json::Map::new();
    for key in [
        "requestID",
        "formID",
        "replySessionID",
        "kind",
        "fieldCount",
        "decisions",
        "outcome",
        "messageID",
        "idleMessageID",
        "background",
    ] {
        if let Some(value) = data.get(key) {
            compact.insert(key.to_string(), value.clone());
        }
    }
    compact.insert("truncated".into(), json!(true));
    notification_json(notification, &body, &serde_json::Value::Object(compact))
}

pub(super) fn merge_sent_devices(
    previous: Option<&serde_json::Value>,
    current: &[String],
) -> Vec<String> {
    let mut ids = previous
        .and_then(|value| value.get("devices"))
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .map(str::to_string)
        .collect::<Vec<_>>();
    ids.extend(current.iter().cloned());
    ids.sort();
    ids.dedup();
    ids
}

pub(super) fn enabled_level(
    device: &Stored,
    sessions: &IndexMap<String, PushBell>,
    session_id: &str,
) -> PushLevel {
    device
        .sessions
        .get(session_id)
        .or_else(|| sessions.get(session_id))
        .map_or(device.settings.default, |bell| bell.level)
}
