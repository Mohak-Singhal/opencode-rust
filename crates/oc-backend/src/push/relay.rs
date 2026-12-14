//! Relay transport: posting encrypted payloads to a device's callback with retries, and removing
//! devices the relay reports as gone.

use oc_server::ApiError;
use serde_json::json;

use crate::engine::Engine;

use super::{DEVICE_PREFIX, Stored, publish, stored};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RelayResult {
    Sent,
    Gone,
    Rejected,
    Failed,
}

#[async_trait::async_trait]
pub(super) trait PushRelayTransport: Send + Sync {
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
pub(super) fn set_test_relay(
    engine: &Engine,
    relay: Option<std::sync::Arc<dyn PushRelayTransport>>,
) {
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

pub(super) async fn relay_send<R: PushRelayTransport + ?Sized>(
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

pub(super) async fn push_one_with_relay(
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

pub(super) async fn push_one(engine: &Engine, device: &Stored, text: &str, silent: bool) {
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
