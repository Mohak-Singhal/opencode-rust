//! Dispatch incoming sidecar requests and notifications to host services.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Weak;

use async_trait::async_trait;
use serde_json::Value;

use crate::api::{ApiError, ApiRequest};
use crate::process::Incoming;
use crate::protocol::WireError;

use super::{HostEvent, Inner};

/// Serves the sidecar's requests and notifications.
pub(super) struct Handler {
    pub(super) inner: Weak<Inner>,
}

fn api_error(error: ApiError, rpc: bool) -> WireError {
    WireError {
        kind: if rpc {
            error.name.clone().map(Box::new)
        } else {
            None
        },
        message: error.message,
        name: error.name.map(Box::new),
        data: error.data.map(Box::new),
        metadata: None,
    }
}

#[async_trait]
impl Incoming for Handler {
    async fn request(&self, method: String, params: Value) -> Result<Value, WireError> {
        let inner = self
            .inner
            .upgrade()
            .ok_or_else(|| WireError::new("plugin host is shutting down"))?;
        match method.as_str() {
            "aisdk.http.request" | "aisdk.http.response" => {
                return crate::aisdk::http_call(&inner.streams, &method, &params)
                    .await
                    .map_err(WireError::new);
            }
            "npm.add" => {
                // AI SDK provider packages (`loadSDKFactory`): the same npm cache as plugins.
                let spec = params
                    .get("spec")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let bun = inner.bun.resolve().await.map_err(WireError::new)?;
                let installed = inner
                    .npm
                    .add(&bun, &spec)
                    .await
                    .map_err(|e| WireError::new(e.to_string()))?;
                return serde_json::to_value(installed).map_err(|e| WireError::new(e.to_string()));
            }
            _ => {}
        }
        let key = params
            .get("location")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let location = inner
            .reference(&key)
            .ok_or_else(|| WireError::new(format!("Unknown plugin location: {key}")))?;
        match method.as_str() {
            "api" => {
                let name = params
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let plugin = params
                    .get("plugin")
                    .and_then(Value::as_str)
                    .map(String::from);
                let input = params.get("input").cloned().unwrap_or(Value::Null);
                if name.starts_with("storage.") {
                    let plugin =
                        plugin.ok_or_else(|| WireError::new("storage requires a plugin"))?;
                    return crate::storage::handle(inner.api.as_ref(), &plugin, &name, &input)
                        .await
                        .map_err(|e| api_error(e, false));
                }
                let rpc = name == "rpc.call";
                inner
                    .api
                    .call(ApiRequest {
                        location,
                        plugin,
                        method: name,
                        input,
                    })
                    .await
                    .map_err(|e| api_error(e, rpc))
            }
            "invoke" => {
                let handle = params
                    .get("handle")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let args = params
                    .get("args")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                inner
                    .api
                    .invoke(&location, handle, args)
                    .await
                    .map_err(|e| api_error(e, false))
            }
            other => Err(WireError::new(format!("Unknown method: {other}"))),
        }
    }

    fn notification(&self, method: &str, params: Value) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        if method == "aisdk.part" {
            inner.streams.part(&params);
            return;
        }
        if method == "watch" {
            if let Some(file) = params.get("file").and_then(Value::as_str) {
                inner.emit(HostEvent::Watch {
                    file: PathBuf::from(file),
                });
            }
            return;
        }
        let key = params
            .get("location")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if method == "tool.listen" || method == "tool.unlisten" {
            let call = params
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let callback = inner.listen.lock().get(&(key, call)).cloned();
            if let Some(callback) = callback {
                callback(method == "tool.listen");
            }
            return;
        }
        if method == "tool.progress" {
            let call = params
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let callback = inner.progress.lock().get(&(key, call)).cloned();
            if let Some(callback) = callback {
                callback(params.get("metadata").cloned().unwrap_or(Value::Null));
            }
            return;
        }
        let event = {
            let mut locations = inner.locations.lock();
            let Some(state) = locations.get_mut(&key) else {
                return;
            };
            let Some(location) = state.reference.clone() else {
                return;
            };
            match method {
                "domains.changed" => {
                    let domains: Vec<String> =
                        serde_json::from_value(params.get("domains").cloned().unwrap_or_default())
                            .unwrap_or_default();
                    if let Some(active) = params
                        .get("active")
                        .and_then(|a| serde_json::from_value::<HashSet<String>>(a.clone()).ok())
                    {
                        state.domains = active;
                    }
                    for domain in &domains {
                        *state.revisions.entry(domain.clone()).or_default() += 1;
                    }
                    Some(HostEvent::DomainsChanged {
                        location,
                        domains,
                        activation: state.activating > 0,
                    })
                }
                "hooks.changed" => {
                    state.hooks =
                        serde_json::from_value(params.get("hooks").cloned().unwrap_or_default())
                            .unwrap_or_default();
                    Some(HostEvent::HooksChanged { location })
                }
                "rpc.changed" => {
                    state.rpc =
                        serde_json::from_value(params.get("ids").cloned().unwrap_or_default())
                            .unwrap_or_default();
                    Some(HostEvent::RpcChanged { location })
                }
                "plugins.changed" => {
                    state.inventory = serde_json::from_value(
                        params.get("inventory").cloned().unwrap_or_default(),
                    )
                    .unwrap_or_default();
                    Some(HostEvent::PluginsChanged {
                        location,
                        activation: state.activating > 0,
                    })
                }
                "events.interest" => {
                    state.interest =
                        params.get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
                    None
                }
                _ => None,
            }
        };
        if let Some(event) = event {
            inner.emit(event);
        }
    }
}
