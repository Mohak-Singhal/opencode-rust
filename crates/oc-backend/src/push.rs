//! Mobile push registration and notification preferences (`core/src/push/list.ts`).

use indexmap::IndexMap;
use oc_server::{ApiError, generated::*};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::engine::Engine;

mod delivery;
mod payload;
mod relay;
mod watcher;

#[cfg(test)]
use delivery::{clear_message, view_clears};
#[cfg(test)]
use payload::{
    Notification, merge_sent_devices, notification_message, permission_data, question_data,
};
#[cfg(test)]
use relay::{PushRelayTransport, RelayResult, push_one_with_relay, relay_send, set_test_relay};
pub use watcher::install_watcher;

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

/// Upstream `validURL` (`push/list.ts`): parseable, https, no username/password.
fn valid_callback(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    parsed.scheme() == "https" && parsed.username().is_empty() && parsed.password().is_none()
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
            "callbackURL must be an https URL with no username or password",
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
mod tests;
