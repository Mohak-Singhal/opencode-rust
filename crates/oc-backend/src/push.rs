//! Mobile push registration and notification preferences (`core/src/push/list.ts`).

use indexmap::IndexMap;
use oc_schema::message::{AssistantContent, Message};
use oc_server::{ApiError, generated::*};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::engine::Engine;

const DEVICE_PREFIX: &str = "push:device:";
const SESSION_PREFIX: &str = "push:session:";
const SETTINGS_KEY: &str = "push:settings";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Stored {
    id: String,
    name: String,
    platform: PushPlatform,
    #[serde(rename = "callbackURL")]
    callback_url: String,
    #[serde(rename = "expiresAt")]
    expires_at: i64,
    #[serde(rename = "phoneKey")]
    phone_key: String,
    #[serde(rename = "serverKey")]
    server_key: String,
    secret: String,
    settings: PushDeviceSettings,
    sessions: IndexMap<String, PushBell>,
    paused: bool,
    #[serde(rename = "createdAt")]
    created_at: i64,
    #[serde(rename = "updatedAt")]
    updated_at: i64,
}

fn now() -> i64 {
    oc_schema::id::now_ms() as i64
}

fn stored(engine: &Engine, id: &str) -> Result<Option<Stored>, ApiError> {
    engine
        .app
        .db
        .kv_get(&format!("{DEVICE_PREFIX}{id}"))
        .map_err(|e| ApiError::storage("database", e.to_string()))?
        .map(|value| serde_json::from_value(value).map_err(|e| ApiError::defect(e.to_string())))
        .transpose()
}

fn save(engine: &Engine, value: &Stored) -> Result<(), ApiError> {
    let value = serde_json::to_value(value).map_err(|e| ApiError::defect(e.to_string()))?;
    let id = value
        .get("id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| ApiError::defect("stored push device has no id"))?;
    engine
        .app
        .db
        .kv_set(&format!("{DEVICE_PREFIX}{id}"), &value)
        .map_err(|e| ApiError::storage("database", e.to_string()))
}

fn publish(engine: &Engine) {
    engine
        .app
        .bus
        .publish("experimental.push.updated", json!({}), None);
}

fn scan(engine: &Engine, prefix: &str) -> Result<Vec<(String, serde_json::Value)>, ApiError> {
    let mut out = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let (page, next) = engine
            .app
            .db
            .kv_scan(prefix, after.as_deref(), Some(1000))
            .map_err(|e| ApiError::storage("database", e.to_string()))?;
        out.extend(page);
        let Some(cursor) = next else { break };
        after = Some(cursor);
    }
    Ok(out)
}

fn info(engine: &Engine) -> Result<PushInfo, ApiError> {
    let _lock = engine.push_lock.lock();
    let time = now();
    let rows = scan(engine, DEVICE_PREFIX)?;
    let mut devices = Vec::new();
    for (key, value) in rows {
        let Ok(mut device) = serde_json::from_value::<Stored>(value) else {
            engine
                .app
                .db
                .kv_remove(&key)
                .map_err(|e| ApiError::storage("database", e.to_string()))?;
            continue;
        };
        if device.expires_at <= time {
            engine
                .app
                .db
                .kv_remove(&key)
                .map_err(|e| ApiError::storage("database", e.to_string()))?;
            continue;
        }
        let before = device.sessions.len();
        device
            .sessions
            .retain(|_, bell| bell.until.is_none_or(|until| until > time));
        if device.sessions.len() != before {
            save(engine, &device)?;
        }
        devices.push(PushDevice {
            id: device.id,
            name: device.name,
            platform: device.platform,
            expires_at: device.expires_at,
            settings: device.settings,
            paused: device.paused,
            sessions: device.sessions,
            time: PushDeviceTime {
                created: device.created_at,
                updated: device.updated_at,
            },
        });
    }
    let rows = scan(engine, SESSION_PREFIX)?;
    let mut sessions = IndexMap::new();
    for (key, value) in rows {
        let Ok(bell) = serde_json::from_value::<PushBell>(value.clone()) else {
            engine
                .app
                .db
                .kv_remove(&key)
                .map_err(|e| ApiError::storage("database", e.to_string()))?;
            continue;
        };
        if bell.until.is_some_and(|until| until <= time) {
            engine
                .app
                .db
                .kv_remove(&key)
                .map_err(|e| ApiError::storage("database", e.to_string()))?;
            continue;
        }
        sessions.insert(key[SESSION_PREFIX.len()..].to_string(), bell);
    }
    let stored_settings = engine
        .app
        .db
        .kv_get(SETTINGS_KEY)
        .map_err(|e| ApiError::storage("database", e.to_string()))?
        .and_then(|value| serde_json::from_value::<PushSettings>(value).ok());
    let settings = match stored_settings {
        Some(settings) if settings.until.is_some_and(|until| until <= time) => {
            engine
                .app
                .db
                .kv_remove(SETTINGS_KEY)
                .map_err(|e| ApiError::storage("database", e.to_string()))?;
            PushSettings {
                paused: false,
                until: None,
            }
        }
        Some(settings) => settings,
        None => PushSettings {
            paused: false,
            until: None,
        },
    };
    Ok(PushInfo {
        settings,
        devices,
        sessions,
    })
}

fn valid_device_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        })
}

fn valid_callback(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    parsed.as_str() == url
        && parsed.scheme() == "https"
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.query().is_none()
        && parsed.fragment().is_none()
        && matches!(
            parsed.origin().ascii_serialization().as_str(),
            "https://opencode-notify-relay.anomalyco.workers.dev"
                | "https://notify.dev.opencode.ai"
        )
        && parsed
            .path()
            .strip_prefix("/v2/notify/")
            .is_some_and(|token| {
                !token.is_empty()
                    && token
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            })
}

pub fn get(engine: &Engine) -> Result<PushInfo, ApiError> {
    info(engine)
}

pub fn register(
    engine: &Engine,
    id: String,
    input: PushRegister,
) -> Result<PushRegistered, ApiError> {
    let _lock = engine.push_lock.lock();
    if !valid_device_id(&id) {
        return Err(ApiError::invalid_request("Invalid deviceID"));
    }
    if !valid_callback(&input.callback_url) {
        return Err(ApiError::invalid_request(
            "callbackURL must be a /v2/notify/ URL on a notification relay",
        ));
    }
    let time = now();
    if input.expires_at <= time {
        return Err(ApiError::invalid_request("expiresAt must be in the future"));
    }
    let existing = stored(engine, &id)?.filter(|d| d.expires_at > time);
    let settings = input
        .settings
        .or_else(|| existing.as_ref().map(|d| d.settings.clone()))
        .unwrap_or(PushDeviceSettings {
            default: PushLevel::All,
        });
    let (server_key, secret) = if let Some(device) = existing
        .as_ref()
        .filter(|d| d.phone_key == input.public_key)
    {
        (device.server_key.clone(), device.secret.clone())
    } else {
        let agreement = oc_core::push::agree(&input.public_key, &id).ok_or_else(|| {
            ApiError::invalid_request("publicKey must be a base64 uncompressed P-256 public key")
        })?;
        (agreement.server_key, agreement.secret)
    };
    let device = Stored {
        id: id.clone(),
        name: input.name,
        platform: input.platform,
        callback_url: input.callback_url,
        expires_at: input.expires_at,
        phone_key: input.public_key,
        server_key: server_key.clone(),
        secret,
        settings,
        sessions: existing
            .as_ref()
            .map(|d| d.sessions.clone())
            .unwrap_or_default(),
        paused: existing.as_ref().is_some_and(|d| d.paused),
        created_at: existing.as_ref().map_or(time, |d| d.created_at),
        updated_at: time,
    };
    save(engine, &device)?;
    publish(engine);
    Ok(PushRegistered {
        public_key: server_key,
    })
}

pub fn remove(engine: &Engine, id: String) -> Result<(), ApiError> {
    let _lock = engine.push_lock.lock();
    let exists = stored(engine, &id)?.is_some();
    engine
        .app
        .db
        .kv_remove(&format!("{DEVICE_PREFIX}{id}"))
        .map_err(|e| ApiError::storage("database", e.to_string()))?;
    if exists {
        publish(engine);
    }
    Ok(())
}

pub fn update(engine: &Engine, id: String, patch: PushDevicePatch) -> Result<PushDevice, ApiError> {
    let _lock = engine.push_lock.lock();
    let mut device = stored(engine, &id)?
        .filter(|d| d.expires_at > now())
        .ok_or_else(|| ApiError::push_device_not_found(&id))?;
    device.paused = patch.paused.unwrap_or(device.paused);
    device.settings = patch.settings.unwrap_or(device.settings);
    device
        .sessions
        .retain(|_, bell| bell.until.is_none_or(|until| until > now()));
    device.updated_at = now();
    save(engine, &device)?;
    publish(engine);
    Ok(PushDevice {
        id: device.id,
        name: device.name,
        platform: device.platform,
        expires_at: device.expires_at,
        settings: device.settings,
        paused: device.paused,
        sessions: device.sessions,
        time: PushDeviceTime {
            created: device.created_at,
            updated: device.updated_at,
        },
    })
}

pub fn set_device_bell(
    engine: &Engine,
    id: String,
    session_id: String,
    bell: PushBell,
) -> Result<PushBell, ApiError> {
    let _lock = engine.push_lock.lock();
    validate_session(engine, &session_id)?;
    let mut device = stored(engine, &id)?
        .filter(|d| d.expires_at > now())
        .ok_or_else(|| ApiError::push_device_not_found(&id))?;
    validate_bell(&bell)?;
    device.sessions.insert(session_id, bell.clone());
    device.updated_at = now();
    save(engine, &device)?;
    publish(engine);
    Ok(bell)
}

pub fn remove_device_bell(engine: &Engine, id: String, session_id: String) -> Result<(), ApiError> {
    let _lock = engine.push_lock.lock();
    let mut device = stored(engine, &id)?
        .filter(|d| d.expires_at > now())
        .ok_or_else(|| ApiError::push_device_not_found(&id))?;
    if device.sessions.shift_remove(&session_id).is_some() {
        device.updated_at = now();
        save(engine, &device)?;
        publish(engine);
    }
    Ok(())
}

pub fn set_session_bell(
    engine: &Engine,
    session_id: String,
    bell: PushBell,
) -> Result<PushBell, ApiError> {
    let _lock = engine.push_lock.lock();
    validate_session(engine, &session_id)?;
    validate_bell(&bell)?;
    engine
        .app
        .db
        .kv_set(
            &format!("{SESSION_PREFIX}{session_id}"),
            &serde_json::to_value(&bell).map_err(|e| ApiError::defect(e.to_string()))?,
        )
        .map_err(|e| ApiError::storage("database", e.to_string()))?;
    publish(engine);
    Ok(bell)
}

pub fn remove_session_bell(engine: &Engine, session_id: String) -> Result<(), ApiError> {
    let _lock = engine.push_lock.lock();
    engine
        .app
        .db
        .kv_remove(&format!("{SESSION_PREFIX}{session_id}"))
        .map_err(|e| ApiError::storage("database", e.to_string()))?;
    publish(engine);
    Ok(())
}

pub fn set_settings(engine: &Engine, mut settings: PushSettings) -> Result<PushSettings, ApiError> {
    let _lock = engine.push_lock.lock();
    if settings.paused && settings.until.is_some_and(|until| until <= now()) {
        return Err(ApiError::invalid_request("until must be in the future"));
    }
    if !settings.paused {
        settings.until = None;
    }
    engine
        .app
        .db
        .kv_set(
            SETTINGS_KEY,
            &serde_json::to_value(&settings).map_err(|e| ApiError::defect(e.to_string()))?,
        )
        .map_err(|e| ApiError::storage("database", e.to_string()))?;
    publish(engine);
    Ok(settings)
}

#[derive(Debug, Clone)]
struct Notification {
    id: String,
    kind: String,
    session_id: String,
    directory: String,
    time: u64,
    title: String,
    body: String,
    data: serde_json::Value,
    attention: bool,
}

fn question_data(form: &serde_json::Value, reply_session_id: &str) -> serde_json::Value {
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
            if choices {
                if let Some(options) = field["options"]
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
            }
            value
        })
        .collect::<Vec<_>>();
    payload["fields"] = json!(field_payloads);
    payload
}

fn permission_data(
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
        let ch = chars.pop().unwrap();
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

fn notification_message(notification: &Notification) -> String {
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
                if let Some(resource) = resource.as_str() {
                    if let Some(shortened) = shorten(resource, over) {
                        kept.push(json!(shortened));
                    }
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

fn merge_sent_devices(previous: Option<&serde_json::Value>, current: &[String]) -> Vec<String> {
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

fn enabled_level(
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RelayResult {
    Sent,
    Gone,
    Rejected,
    Failed,
}

#[async_trait::async_trait]
trait PushRelayTransport: Send + Sync {
    async fn post(&self, url: &str, body: &serde_json::Value) -> Result<u16, String>;
}

struct HttpPushRelay(reqwest::Client);

#[cfg(test)]
fn test_relay_slot() -> &'static std::sync::Mutex<
    std::collections::HashMap<usize, std::sync::Arc<dyn PushRelayTransport>>,
> {
    static SLOT: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<usize, std::sync::Arc<dyn PushRelayTransport>>>,
    > = std::sync::OnceLock::new();
    SLOT.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

#[cfg(test)]
fn set_test_relay(engine: &Engine, relay: Option<std::sync::Arc<dyn PushRelayTransport>>) {
    let mut slot = test_relay_slot().lock().unwrap();
    let key = engine as *const Engine as usize;
    if let Some(relay) = relay {
        slot.insert(key, relay);
    } else {
        slot.remove(&key);
    }
}

#[async_trait::async_trait]
impl PushRelayTransport for HttpPushRelay {
    async fn post(&self, url: &str, body: &serde_json::Value) -> Result<u16, String> {
        let response = self
            .0
            .post(url)
            .json(body)
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status().as_u16();
        let _ = response.text().await;
        Ok(status)
    }
}

async fn relay_send<R: PushRelayTransport + ?Sized>(
    device_id: &str,
    secret: &str,
    callback_url: &str,
    text: &str,
    silent: bool,
    relay: &R,
) -> RelayResult {
    let Some(boxed) = oc_core::push::seal(secret, device_id, text) else {
        return RelayResult::Failed;
    };
    let body = if silent {
        json!({"box":boxed,"silent":true})
    } else {
        json!({"box":boxed})
    };
    for attempt in 0..3 {
        match relay.post(callback_url, &body).await {
            Ok(404 | 410) => return RelayResult::Gone,
            Ok(200..=299) => return RelayResult::Sent,
            Ok(400..=499) => return RelayResult::Rejected,
            Err(error) => tracing::warn!(device_id, %error, attempt, "push relay request failed"),
            Ok(status) => tracing::warn!(device_id, status, attempt, "push relay request failed"),
        }
        if attempt < 2 {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    }
    RelayResult::Failed
}

async fn push_one_with_relay(
    engine: &Engine,
    device: &Stored,
    text: &str,
    silent: bool,
    relay: &dyn PushRelayTransport,
) {
    let result = relay_send(
        &device.id,
        &device.secret,
        &device.callback_url,
        text,
        silent,
        relay,
    )
    .await;
    match result {
        RelayResult::Gone => {
            if let Err(error) = remove_gone(engine, &device.id, &device.callback_url) {
                tracing::warn!(device_id = %device.id, %error, "failed to remove gone push device");
            }
        }
        RelayResult::Sent => {}
        RelayResult::Rejected => {
            tracing::warn!(device_id = %device.id, "push relay rejected notification")
        }
        RelayResult::Failed => {
            tracing::warn!(device_id = %device.id, "gave up sending push notification")
        }
    }
}

fn remove_gone(engine: &Engine, id: &str, callback_url: &str) -> Result<(), ApiError> {
    // Serialize the callback comparison and deletion with registration so a stale relay response
    // cannot delete a device that re-registered while the request was in flight.
    let _lock = engine.push_lock.lock();
    let current = stored(engine, id)?;
    if !current.is_some_and(|device| device.callback_url == callback_url) {
        return Ok(());
    }
    engine
        .app
        .db
        .kv_remove(&format!("{DEVICE_PREFIX}{id}"))
        .map_err(|e| ApiError::storage("database", e.to_string()))?;
    publish(engine);
    Ok(())
}

async fn push_one(engine: &Engine, device: &Stored, text: &str, silent: bool) {
    #[cfg(test)]
    {
        let relay = test_relay_slot()
            .lock()
            .unwrap()
            .get(&(engine as *const Engine as usize))
            .cloned();
        if let Some(relay) = relay {
            push_one_with_relay(engine, device, text, silent, relay.as_ref()).await;
            return;
        }
    }

    let client = match reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(10))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            tracing::warn!(%error, "failed to create push relay client");
            return;
        }
    };
    push_one_with_relay(engine, device, text, silent, &HttpPushRelay(client)).await;
}

async fn deliver(engine: &Engine, notification: Notification) {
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

fn clear_message(id: &str, time: u64) -> String {
    json!({"v":1,"type":"clear","ids":[id],"time":time}).to_string()
}

async fn clear(engine: &Engine, ids: &[String], time: u64) {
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

async fn clear_session(engine: &Engine, session_id: &str, time: u64) {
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

fn forget_session(engine: &Engine, session_id: &str) {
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

fn notification_title(engine: &Engine, session_id: &str) -> Option<(String, String, String)> {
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

fn deliver_finished(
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
fn view_clears(created: u64, idle: u64) -> bool {
    created.saturating_sub(idle) >= 5_000
}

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
                    if let Some(session_id) = event.data["sessionID"].as_str() {
                        if let Some(ids) = asking.get_mut(session_id) {
                            ids.remove(event.data["requestID"].as_str().unwrap_or_default());
                        }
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
                    if view_clears(event.created, idle) {
                        if let Some(id) = event.data["sessionID"].as_str() {
                            clear(&engine, &[id.to_string()], event.created).await;
                        }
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

fn validate_bell(bell: &PushBell) -> Result<(), ApiError> {
    if bell.until.is_some_and(|until| until <= now()) {
        return Err(ApiError::invalid_request("until must be in the future"));
    }
    Ok(())
}

fn validate_session(engine: &Engine, id: &str) -> Result<(), ApiError> {
    let session = engine
        .app
        .db
        .session_get(id)
        .map_err(|e| ApiError::storage("database", e.to_string()))?;
    if session.is_some_and(|session| session.parent_id.is_some()) {
        return Err(ApiError::invalid_request(
            "Set the bell on the top-level session, not on a subagent",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use std::collections::VecDeque;

    #[derive(Default)]
    struct MockRelay {
        results: std::sync::Mutex<VecDeque<Result<u16, String>>>,
        requests: std::sync::Mutex<Vec<(String, serde_json::Value)>>,
    }

    #[async_trait::async_trait]
    impl PushRelayTransport for MockRelay {
        async fn post(&self, url: &str, body: &serde_json::Value) -> Result<u16, String> {
            self.requests
                .lock()
                .unwrap()
                .push((url.to_string(), body.clone()));
            self.results.lock().unwrap().pop_front().unwrap_or(Ok(200))
        }
    }

    fn test_engine() -> (std::sync::Arc<Engine>, tempfile::TempDir) {
        let root = tempfile::tempdir().unwrap();
        let path = |name: &str| {
            let path = root.path().join(name);
            std::fs::create_dir_all(&path).unwrap();
            path
        };
        let global = oc_util::Global {
            home: path("home"),
            data: path("data"),
            cache: path("cache"),
            config: path("config"),
            state: path("state"),
            tmp: path("tmp"),
            bin: path("bin"),
            log: path("log"),
            repos: path("repos"),
        };
        let app = oc_core::app::App::new(global, oc_storage::Database::memory().unwrap(), "1.2.3");
        (Engine::new(app), root)
    }

    fn stored_test_device(id: &str) -> Stored {
        Stored {
            id: id.into(),
            name: "Mock phone".into(),
            platform: PushPlatform::Ios,
            callback_url: "https://notify.dev.opencode.ai/v2/notify/mock".into(),
            expires_at: now() + 60_000,
            phone_key: String::new(),
            server_key: String::new(),
            secret: base64::engine::general_purpose::STANDARD.encode([7u8; 32]),
            settings: PushDeviceSettings {
                default: PushLevel::All,
            },
            sessions: IndexMap::new(),
            paused: false,
            created_at: now(),
            updated_at: now(),
        }
    }

    fn insert_top_level_session(engine: &Engine, id: &str) {
        engine.app.db.with(|conn| {
            conn.execute(
                "INSERT OR IGNORE INTO project (id, worktree, time_created, time_updated, time_active, sandboxes) VALUES ('global', '/push-test', 1, 1, 0, '[]')",
                [],
            )?;
            conn.execute(
                "INSERT INTO session_v2 (id, project_id, slug, directory, title, version, time_created, time_updated) VALUES (?1, 'global', 'push-test', '/push-test', 'Push test', '2.4.2', 1, 1)",
                [id],
            )?;
            Ok(())
        }).unwrap();
    }

    async fn wait_until(mut ready: impl FnMut() -> bool) {
        for _ in 0..200 {
            if ready() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(ready(), "timed out waiting for push watcher state");
    }

    #[test]
    fn view_clear_boundary_matches_upstream() {
        assert!(!view_clears(9_999, 5_000));
        assert!(view_clears(10_000, 5_000));
        assert!(view_clears(10_001, 5_000));
        assert!(!view_clears(1_000, 5_000));
    }

    #[test]
    fn notification_payloads_keep_the_relay_limit_and_mark_truncation() {
        let notification = Notification {
            id: "form-1".into(),
            kind: "form".into(),
            session_id: "ses_1".into(),
            directory: "/repo".into(),
            time: 1,
            title: "OpenCode".into(),
            body: "尋".repeat(800),
            data: json!({"resources":["resource-".repeat(500),"later"]}),
            attention: true,
        };
        let message = notification_message(&notification);
        assert!(message.len() <= 2600, "payload bytes: {}", message.len());
        let value: serde_json::Value = serde_json::from_str(&message).unwrap();
        assert_eq!(value["data"]["truncated"], true);
        assert_eq!(value["type"], "form");
        assert_eq!(value["time"], 1);
        assert_eq!(value["directory"], "/repo");
        assert_eq!(value["attention"], true);
        assert_eq!(value["data"]["resourceCount"], 2);
        let body = value["body"].as_str().unwrap();
        assert_eq!(body.chars().count(), 200);
        assert!(body.ends_with('…'));
        assert!(value["data"]["resources"][0].as_str().unwrap().len() < 4500);
    }

    #[test]
    fn oversized_data_uses_upstream_cut_order_before_compacting() {
        let notification = Notification {
            id: "form-2".into(),
            kind: "form".into(),
            session_id: "ses_1".into(),
            directory: "/repo".into(),
            time: 2,
            title: "OpenCode".into(),
            body: "Question".into(),
            data: json!({"inlineReply":true,"text":"verbose".repeat(500),"error":{"type":"provider","message":"failure ".repeat(500)}}),
            attention: true,
        };
        let value: serde_json::Value =
            serde_json::from_str(&notification_message(&notification)).unwrap();
        assert!(value["data"].get("inlineReply").is_none());
        assert!(value["data"].get("text").is_none());
        assert_eq!(value["data"]["truncated"], true);
        assert!(
            value["data"]["error"]["message"]
                .as_str()
                .unwrap()
                .ends_with('…')
        );
    }

    #[test]
    fn clear_payload_matches_the_upstream_v2_envelope() {
        assert_eq!(
            clear_message("form_1", 42),
            r#"{"v":1,"type":"clear","ids":["form_1"],"time":42}"#
        );
    }

    #[test]
    fn sent_target_tracking_keeps_previous_recipients_and_deduplicates() {
        let previous = json!({"sessionID":"ses_1","devices":["device_b","device_a"]});
        let current = vec!["device_a".to_string(), "device_c".to_string()];
        assert_eq!(
            merge_sent_devices(Some(&previous), &current),
            ["device_a", "device_b", "device_c"]
        );
    }

    #[test]
    fn question_payload_preserves_reply_target_fields_and_choice_details() {
        let form = json!({
            "id":"form_1","title":"Pick","metadata":{"kind":"question","tool":{"messageID":"msg_1","id":"call_1"}},
            "fields":[{"key":"answer","type":"string","title":"Answer","description":"Choose","custom":true,
                "options":[{"label":"One","value":"1","description":"First"},{"label":"Two"}]},
                {"key":"why","type":"text"}]
        });
        let value = question_data(&form, "ses_child");
        assert_eq!(value["replySessionID"], "ses_child");
        assert_eq!(value["fieldCount"], 2);
        assert!(value.get("inlineReply").is_none());
        assert_eq!(value["source"]["messageID"], "msg_1");
        assert_eq!(value["fields"][0]["options"][0]["value"], "1");
        assert_eq!(value["fields"][0]["options"][1].get("value"), None);
    }

    #[test]
    fn permission_payload_advertises_available_decisions() {
        let request = json!({"action":"file.write","resources":["src/lib.rs"],"save":["allow"],"message":"why","source":{"type":"tool"}});
        let value = permission_data(&request, "ses_child", "perm_1");
        assert_eq!(value["replySessionID"], "ses_child");
        assert_eq!(value["decisions"], json!(["once", "always", "reject"]));
        assert_eq!(value["save"], json!(["allow"]));
        assert_eq!(value["message"], "why");
    }

    #[tokio::test]
    async fn relay_posts_encrypted_v2_boxes_and_retries_server_failures() {
        let relay = MockRelay::default();
        *relay.results.lock().unwrap() = VecDeque::from([Ok(503), Ok(204)]);
        let secret = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
        assert_eq!(
            relay_send(
                "device_1",
                &secret,
                "https://relay.invalid/v2/notify/token",
                "{\"v\":1}",
                false,
                &relay
            )
            .await,
            RelayResult::Sent
        );
        let requests = relay.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(
            requests
                .iter()
                .all(|(url, _)| url == "https://relay.invalid/v2/notify/token")
        );
        assert_eq!(requests[0].1, requests[1].1);
        assert_eq!(requests[0].1.as_object().unwrap().len(), 1);
        let boxed = base64::engine::general_purpose::STANDARD
            .decode(requests[0].1["box"].as_str().unwrap())
            .unwrap();
        assert!(boxed.len() > 12 + 16);
    }

    #[tokio::test]
    async fn relay_stops_for_gone_devices_and_client_rejections() {
        for (status, expected) in [
            (404, RelayResult::Gone),
            (410, RelayResult::Gone),
            (400, RelayResult::Rejected),
            (403, RelayResult::Rejected),
        ] {
            let relay = MockRelay::default();
            *relay.results.lock().unwrap() = VecDeque::from([Ok(status), Ok(200)]);
            let secret = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
            let result = relay_send(
                "device_1",
                &secret,
                "https://relay.invalid/v2/notify/token",
                "{}",
                true,
                &relay,
            )
            .await;
            assert_eq!(result, expected);
            let requests = relay.requests.lock().unwrap();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].1["silent"], true);
            assert_eq!(requests[0].1.as_object().unwrap().len(), 2);
        }
    }

    #[tokio::test]
    async fn gone_relay_responses_remove_the_durable_device_record() {
        for status in [404, 410] {
            let (engine, _root) = test_engine();
            let device = stored_test_device(&format!("device_{status}"));
            save(&engine, &device).unwrap();
            let relay = MockRelay::default();
            *relay.results.lock().unwrap() = VecDeque::from([Ok(status)]);

            push_one_with_relay(&engine, &device, "{}", false, &relay).await;

            assert!(
                stored(&engine, &device.id).unwrap().is_none(),
                "status {status}"
            );
            assert_eq!(relay.requests.lock().unwrap().len(), 1);
        }
    }

    struct ReRegisterRelay {
        engine: std::sync::Arc<Engine>,
        replacement: Stored,
    }

    #[async_trait::async_trait]
    impl PushRelayTransport for ReRegisterRelay {
        async fn post(&self, _url: &str, _body: &serde_json::Value) -> Result<u16, String> {
            // Simulate a registration changing the callback while the old callback is in flight.
            save(&self.engine, &self.replacement).unwrap();
            Ok(410)
        }
    }

    #[tokio::test]
    async fn gone_response_for_old_callback_preserves_reregistered_device() {
        let (engine, _root) = test_engine();
        let original = stored_test_device("device_reregistered");
        save(&engine, &original).unwrap();
        let mut replacement = original.clone();
        replacement.callback_url = "https://notify.dev.opencode.ai/v2/notify/new-token".into();
        replacement.updated_at += 1;
        let relay = ReRegisterRelay {
            engine: engine.clone(),
            replacement: replacement.clone(),
        };

        push_one_with_relay(&engine, &original, "{}", false, &relay).await;

        assert_eq!(
            stored(&engine, &original.id).unwrap().unwrap().callback_url,
            replacement.callback_url
        );
    }

    #[tokio::test]
    async fn bus_archive_and_delete_events_clear_sent_targets_and_bells() {
        let (engine, _root) = test_engine();
        let mut device = stored_test_device("device_bus");
        device.sessions.insert(
            "ses_deleted".into(),
            PushBell {
                level: PushLevel::Attention,
                until: None,
            },
        );
        save(&engine, &device).unwrap();
        let relay = std::sync::Arc::new(MockRelay::default());
        set_test_relay(&engine, Some(relay.clone()));
        engine
            .app
            .db
            .kv_set(
                "push:sent:notify_archived",
                &json!({"sessionID":"ses_archived","devices":[device.id.clone()]}),
            )
            .unwrap();
        engine
            .app
            .db
            .kv_set(
                "push:sent:notify_deleted",
                &json!({"sessionID":"ses_deleted","devices":[device.id.clone()]}),
            )
            .unwrap();

        engine.app.bus.publish(
            "session.archived",
            json!({"sessionID":"ses_archived"}),
            None,
        );
        for _ in 0..100 {
            if engine
                .app
                .db
                .kv_get("push:sent:notify_archived")
                .unwrap()
                .is_none()
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(
            engine
                .app
                .db
                .kv_get("push:sent:notify_archived")
                .unwrap()
                .is_none()
        );
        wait_until(|| !relay.requests.lock().unwrap().is_empty()).await;
        assert_eq!(relay.requests.lock().unwrap()[0].1["silent"], true);

        engine
            .app
            .bus
            .publish("session.deleted", json!({"sessionID":"ses_deleted"}), None);
        for _ in 0..100 {
            let current = stored(&engine, &device.id).unwrap().unwrap();
            if !current.sessions.contains_key("ses_deleted") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let current = stored(&engine, &device.id).unwrap().unwrap();
        assert!(!current.sessions.contains_key("ses_deleted"));
        assert!(
            engine
                .app
                .db
                .kv_get("push:sent:notify_deleted")
                .unwrap()
                .is_none()
        );
        wait_until(|| relay.requests.lock().unwrap().len() >= 2).await;
        assert!(
            relay
                .requests
                .lock()
                .unwrap()
                .iter()
                .all(|request| request.1["silent"] == true)
        );
        set_test_relay(&engine, None);
    }

    #[tokio::test]
    async fn bus_question_delivery_and_reply_clear_use_registered_device() {
        let (engine, _root) = test_engine();
        insert_top_level_session(&engine, "ses_bus_question");
        let device = stored_test_device("device_bus_question");
        save(&engine, &device).unwrap();
        let relay = std::sync::Arc::new(MockRelay::default());
        set_test_relay(&engine, Some(relay.clone()));
        engine.app.bus.publish(
            "form.created",
            json!({"form":{"id":"form_bus_question","sessionID":"ses_bus_question","title":"Question","metadata":{"kind":"question"},"fields":[{"key":"answer","type":"string","title":"Choose","options":[{"label":"Yes"}]}]}}),
            None,
        );
        wait_until(|| {
            engine
                .app
                .db
                .kv_get("push:sent:form_bus_question")
                .unwrap()
                .is_some()
                && !relay.requests.lock().unwrap().is_empty()
        })
        .await;
        let sent = engine
            .app
            .db
            .kv_get("push:sent:form_bus_question")
            .unwrap()
            .unwrap();
        assert_eq!(sent["sessionID"], "ses_bus_question");
        assert_eq!(sent["devices"], json!([device.id]));
        let first = relay.requests.lock().unwrap()[0].1.clone();
        assert!(
            first
                .get("box")
                .and_then(serde_json::Value::as_str)
                .is_some()
        );
        assert!(first.get("silent").is_none());
        engine.app.bus.publish(
            "form.replied",
            json!({"id":"form_bus_question","sessionID":"ses_bus_question"}),
            None,
        );
        wait_until(|| {
            engine
                .app
                .db
                .kv_get("push:sent:form_bus_question")
                .unwrap()
                .is_none()
                && relay.requests.lock().unwrap().len() >= 2
        })
        .await;
        assert_eq!(relay.requests.lock().unwrap()[1].1["silent"], true);
        set_test_relay(&engine, None);
    }

    #[tokio::test]
    async fn watcher_lifecycle_requires_a_step_and_respects_view_delay() {
        let (engine, _root) = test_engine();
        insert_top_level_session(&engine, "ses_bus_lifecycle");
        let device = stored_test_device("device_bus_lifecycle");
        save(&engine, &device).unwrap();
        let relay = std::sync::Arc::new(MockRelay::default());
        set_test_relay(&engine, Some(relay.clone()));
        engine.app.bus.publish(
            "session.execution.succeeded",
            json!({"sessionID":"ses_bus_lifecycle"}),
            None,
        );
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        assert!(
            engine
                .app
                .db
                .kv_get("push:sent:ses_bus_lifecycle")
                .unwrap()
                .is_none()
        );
        engine.app.bus.publish(
            "session.step.started",
            json!({"sessionID":"ses_bus_lifecycle"}),
            None,
        );
        engine.app.bus.publish(
            "session.execution.succeeded",
            json!({"sessionID":"ses_bus_lifecycle"}),
            None,
        );
        wait_until(|| {
            engine
                .app
                .db
                .kv_get("push:sent:ses_bus_lifecycle")
                .unwrap()
                .is_some()
                && !relay.requests.lock().unwrap().is_empty()
        })
        .await;
        let recent_idle = oc_schema::id::now_ms();
        engine.app.bus.publish(
            "session.viewed",
            json!({"sessionID":"ses_bus_lifecycle","idle":recent_idle}),
            None,
        );
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        assert!(
            engine
                .app
                .db
                .kv_get("push:sent:ses_bus_lifecycle")
                .unwrap()
                .is_some()
        );
        engine.app.bus.publish(
            "session.viewed",
            json!({"sessionID":"ses_bus_lifecycle","idle":recent_idle.saturating_sub(6_000)}),
            None,
        );
        wait_until(|| {
            engine
                .app
                .db
                .kv_get("push:sent:ses_bus_lifecycle")
                .unwrap()
                .is_none()
                && relay.requests.lock().unwrap().len() >= 2
        })
        .await;
        assert_eq!(
            relay.requests.lock().unwrap().last().unwrap().1["silent"],
            true
        );
        set_test_relay(&engine, None);
    }

    #[tokio::test]
    async fn relay_gives_up_after_three_network_or_server_failures() {
        let relay = MockRelay::default();
        *relay.results.lock().unwrap() = VecDeque::from([Err("offline".into()), Ok(503), Ok(502)]);
        let secret = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
        assert_eq!(
            relay_send(
                "device_1",
                &secret,
                "https://relay.invalid/v2/notify/token",
                "{}",
                false,
                &relay
            )
            .await,
            RelayResult::Failed
        );
        assert_eq!(relay.requests.lock().unwrap().len(), 3);
    }

    fn open_relay_box(device: &Stored, req: &serde_json::Value) -> serde_json::Value {
        let boxed = req["box"]
            .as_str()
            .expect("relay request should contain box");
        let plain = oc_core::push::open(&device.secret, &device.id, boxed)
            .expect("relay box should decrypt with device secret and id");
        serde_json::from_str(&plain).expect("decrypted box should be valid json")
    }

    #[tokio::test]
    async fn bus_permission_asked_reply_and_interrupted_clear_and_hold_turn() {
        let (engine, _root) = test_engine();
        insert_top_level_session(&engine, "ses_perm_test");
        let device = stored_test_device("device_perm_test");
        save(&engine, &device).unwrap();
        let relay = std::sync::Arc::new(MockRelay::default());
        set_test_relay(&engine, Some(relay.clone()));

        engine.app.bus.publish(
            "permission.asked",
            json!({
                "id": "req_perm_1",
                "sessionID": "ses_perm_test",
                "action": "bash",
                "permission": "bash",
                "patterns": ["ls"]
            }),
            None,
        );
        wait_until(|| relay.requests.lock().unwrap().len() == 1).await;
        let first = open_relay_box(&device, &relay.requests.lock().unwrap()[0].1);
        assert_eq!(first["type"], "permission");
        assert_eq!(first["data"]["requestID"], "req_perm_1");
        assert_eq!(first["data"]["action"], "bash");

        engine.app.bus.publish(
            "permission.replied",
            json!({"sessionID": "ses_perm_test", "requestID": "req_perm_1", "reply": "once"}),
            None,
        );
        wait_until(|| {
            engine
                .app
                .db
                .kv_get("push:sent:req_perm_1")
                .unwrap()
                .is_none()
                && relay.requests.lock().unwrap().len() == 2
        })
        .await;
        let cleared = open_relay_box(&device, &relay.requests.lock().unwrap()[1].1);
        assert_eq!(cleared["type"], "clear");
        assert_eq!(cleared["ids"], json!(["req_perm_1"]));

        engine.app.bus.publish(
            "permission.asked",
            json!({
                "id": "req_perm_2",
                "sessionID": "ses_perm_test",
                "action": "edit",
                "permission": "edit"
            }),
            None,
        );
        wait_until(|| relay.requests.lock().unwrap().len() == 3).await;
        engine.app.bus.publish(
            "session.step.started",
            json!({"sessionID": "ses_perm_test"}),
            None,
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        engine.app.bus.publish(
            "session.execution.interrupted",
            json!({"sessionID": "ses_perm_test"}),
            None,
        );
        wait_until(|| {
            engine
                .app
                .db
                .kv_get("push:sent:req_perm_2")
                .unwrap()
                .is_none()
                && relay.requests.lock().unwrap().len() == 4
        })
        .await;
        let interrupted_clear = open_relay_box(&device, &relay.requests.lock().unwrap()[3].1);
        assert_eq!(interrupted_clear["type"], "clear");
        assert_eq!(interrupted_clear["ids"], json!(["req_perm_2"]));
        // Interrupted runs never deliver a turn notification afterwards.
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        assert_eq!(relay.requests.lock().unwrap().len(), 4);
        set_test_relay(&engine, None);
    }

    #[tokio::test]
    async fn bus_form_cancelled_and_user_inbox_clear() {
        let (engine, _root) = test_engine();
        insert_top_level_session(&engine, "ses_inbox_test");
        let device = stored_test_device("device_inbox_test");
        save(&engine, &device).unwrap();
        let relay = std::sync::Arc::new(MockRelay::default());
        set_test_relay(&engine, Some(relay.clone()));

        engine.app.bus.publish(
            "form.created",
            json!({"form":{"id":"form_cancel_1","sessionID":"ses_inbox_test","title":"Confirm","metadata":{"kind":"question"},"fields":[{"key":"ok","type":"string","title":"Proceed?"}]}}),
            None,
        );
        wait_until(|| relay.requests.lock().unwrap().len() == 1).await;
        engine.app.bus.publish(
            "form.cancelled",
            json!({"id": "form_cancel_1", "sessionID": "ses_inbox_test"}),
            None,
        );
        wait_until(|| {
            engine
                .app
                .db
                .kv_get("push:sent:form_cancel_1")
                .unwrap()
                .is_none()
                && relay.requests.lock().unwrap().len() == 2
        })
        .await;
        let cancelled = open_relay_box(&device, &relay.requests.lock().unwrap()[1].1);
        assert_eq!(cancelled["type"], "clear");
        assert_eq!(cancelled["ids"], json!(["form_cancel_1"]));

        engine.app.bus.publish(
            "session.step.started",
            json!({"sessionID": "ses_inbox_test"}),
            None,
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        engine.app.bus.publish(
            "session.execution.succeeded",
            json!({"sessionID": "ses_inbox_test"}),
            None,
        );
        wait_until(|| {
            engine
                .app
                .db
                .kv_get("push:sent:ses_inbox_test")
                .unwrap()
                .is_some()
                && relay.requests.lock().unwrap().len() == 3
        })
        .await;
        let turn = open_relay_box(&device, &relay.requests.lock().unwrap()[2].1);
        assert_eq!(turn["type"], "turn");

        // Synthetic inbox items do not clear turn notifications.
        engine.app.bus.publish(
            "session.inbox.enqueued",
            json!({"sessionID": "ses_inbox_test", "item": {"type": "synthetic"}}),
            None,
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        assert_eq!(relay.requests.lock().unwrap().len(), 3);

        // User inbox items clear the session's turn notification.
        engine.app.bus.publish(
            "session.inbox.enqueued",
            json!({"sessionID": "ses_inbox_test", "item": {"type": "user"}}),
            None,
        );
        wait_until(|| {
            engine
                .app
                .db
                .kv_get("push:sent:ses_inbox_test")
                .unwrap()
                .is_none()
                && relay.requests.lock().unwrap().len() == 4
        })
        .await;
        let user_clear = open_relay_box(&device, &relay.requests.lock().unwrap()[3].1);
        assert_eq!(user_clear["type"], "clear");
        assert_eq!(user_clear["ids"], json!(["ses_inbox_test"]));
        set_test_relay(&engine, None);
    }

    #[tokio::test]
    async fn bus_failed_turn_decodes_idle_message_id_text_error_background_and_subagent_hold() {
        let (engine, _root) = test_engine();
        insert_top_level_session(&engine, "ses_fail_test");
        let device = stored_test_device("device_fail_test");
        save(&engine, &device).unwrap();
        let relay = std::sync::Arc::new(MockRelay::default());
        set_test_relay(&engine, Some(relay.clone()));

        let long_text = format!("prefix-{}", "x".repeat(600));
        let expected_tail: String = long_text
            .chars()
            .rev()
            .take(500)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let msg_data = json!({
            "agent": "build",
            "model": {"providerID": "anthropic", "id": "claude"},
            "content": [{"type": "text", "text": long_text}],
            "time": {"created": 100, "completed": 200}
        });
        engine
            .app
            .db
            .with(|c| {
                c.execute(
                    "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES ('msg_last_asst', 'ses_fail_test', 'assistant', 1, 100, 200, ?)",
                    rusqlite::params![msg_data.to_string()],
                )
            })
            .unwrap();

        let sub_release = std::sync::Arc::new(tokio::sync::Notify::new());
        let sub_wait = sub_release.clone();
        engine.app.jobs.start_input(oc_core::job::StartInput {
            id: "job_sub".into(),
            kind: "subagent".into(),
            title: Some("Sub".into()),
            metadata_session: None,
            recovery: Some(oc_tools::host::JobRecovery::Subagent {
                parent_session_id: "ses_fail_test".into(),
                child_session_id: "ses_child_sub".into(),
                agent: "explore".into(),
                description: "Sub".into(),
                outstanding: None,
            }),
            notification_id: None,
            background: true,
            run: Box::pin(async move {
                sub_wait.notified().await;
                Ok("done".into())
            }),
        });
        let code_release = std::sync::Arc::new(tokio::sync::Notify::new());
        let code_wait = code_release.clone();
        engine.app.jobs.start_input(oc_core::job::StartInput {
            id: "job_tool".into(),
            kind: "codemode".into(),
            title: Some("Code".into()),
            metadata_session: None,
            recovery: Some(oc_tools::host::JobRecovery::Codemode {
                session_id: "ses_fail_test".into(),
                job_id: "job_tool".into(),
            }),
            notification_id: None,
            background: true,
            run: Box::pin(async move {
                code_wait.notified().await;
                Ok("done".into())
            }),
        });

        // While a subagent job is running on the session, succeeded turn notification is held back.
        engine.app.bus.publish(
            "session.step.started",
            json!({"sessionID": "ses_fail_test"}),
            None,
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        engine.app.bus.publish(
            "session.execution.succeeded",
            json!({"sessionID": "ses_fail_test"}),
            None,
        );
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        assert_eq!(relay.requests.lock().unwrap().len(), 0);

        // Cancel the subagent job (leaving the codemode background job) and fire execution.failed.
        engine.app.jobs.cancel("job_sub");
        sub_release.notify_one();
        engine.app.bus.publish(
            "session.step.started",
            json!({"sessionID": "ses_fail_test"}),
            None,
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        engine.app.bus.publish(
            "session.execution.failed",
            json!({
                "sessionID": "ses_fail_test",
                "error": {
                    "type": "api",
                    "message": "boom",
                    "status": 502,
                    "retryAfterMs": 2500
                }
            }),
            None,
        );
        wait_until(|| relay.requests.lock().unwrap().len() == 1).await;
        let payload = open_relay_box(&device, &relay.requests.lock().unwrap()[0].1);
        assert_eq!(payload["type"], "turn");
        assert_eq!(payload["data"]["outcome"], "failed");
        let idle_id = payload["data"]["idleMessageID"].as_str().unwrap();
        assert!(
            idle_id.starts_with("msg_"),
            "expected idleMessageID with msg_ prefix, got {idle_id}"
        );
        assert_eq!(payload["data"]["messageID"], "msg_last_asst");
        assert_eq!(payload["data"]["text"], expected_tail);
        assert_eq!(
            payload["data"]["error"],
            json!({"type": "api", "message": "boom", "status": 502, "retryAfterMs": 2500})
        );
        assert_eq!(payload["data"]["background"], json!({"codemode": 1}));
        code_release.notify_one();
        set_test_relay(&engine, None);
    }
}
