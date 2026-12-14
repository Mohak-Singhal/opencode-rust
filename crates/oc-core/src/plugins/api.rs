//! The core implementation of the plugin host API.

use std::sync::{Arc, Weak};

use async_trait::async_trait;
use oc_plugin::{ApiError, ApiRequest, LocationRef, PluginApi, StorageEntry, StorageScan};
use serde_json::{Value, json};

use super::{DomainChange, Plugins, domain_event};

/// The core's own [`PluginApi`]: storage, host-service methods and native handles. The backend
/// installs one that adds the HTTP-equivalent methods.
pub struct CoreApi {
    plugins: Weak<Plugins>,
}

impl CoreApi {
    pub fn new(plugins: Weak<Plugins>) -> Self {
        CoreApi { plugins }
    }

    fn plugins(&self) -> Result<Arc<Plugins>, ApiError> {
        self.plugins
            .upgrade()
            .ok_or_else(|| ApiError::new("plugin host is shutting down"))
    }
}

fn kv_error(e: anyhow::Error) -> ApiError {
    ApiError::new(e.to_string())
}

#[async_trait]
impl PluginApi for CoreApi {
    async fn call(&self, request: ApiRequest) -> Result<Value, ApiError> {
        let plugins = self.plugins()?;
        match plugins.core_call(&request).await {
            Some(result) => result,
            None => Err(ApiError::unsupported(&request.method)),
        }
    }

    async fn invoke(
        &self,
        location: &LocationRef,
        handle: &str,
        args: Vec<Value>,
    ) -> Result<Value, ApiError> {
        self.plugins()?.invoke_native(location, handle, args).await
    }

    async fn storage_get(&self, key: &str) -> Result<Option<Value>, ApiError> {
        self.plugins()?.kv().kv_get(key).map_err(kv_error)
    }

    async fn storage_set(&self, key: &str, value: Value) -> Result<(), ApiError> {
        self.plugins()?.kv().kv_set(key, &value).map_err(kv_error)
    }

    async fn storage_remove(&self, key: &str) -> Result<(), ApiError> {
        self.plugins()?.kv().kv_remove(key).map_err(kv_error)
    }

    async fn storage_scan(
        &self,
        prefix: &str,
        after: Option<&str>,
        limit: Option<u64>,
    ) -> Result<StorageScan, ApiError> {
        let (entries, next) = self
            .plugins()?
            .kv()
            .kv_scan(prefix, after, limit.map(|l| l as usize))
            .map_err(kv_error)?;
        Ok(StorageScan {
            entries: entries
                .into_iter()
                .map(|(key, value)| StorageEntry { key, value })
                .collect(),
            next,
        })
    }
}

impl Plugins {
    /// Answers the host-service API methods that have no HTTP endpoint (`<domain>.reload`,
    /// `tool.list`, `event.publish`, `rpc.call`); `None` for everything else.
    pub async fn core_call(&self, request: &ApiRequest) -> Option<Result<Value, ApiError>> {
        let key = request.location.key();
        let method = request.method.as_str();
        if let Some(domain) = method.strip_suffix(".reload") {
            self.invalidate(&key, domain);
            if domain_event(domain).is_some() {
                self.notify_domain(
                    &key,
                    domain,
                    Some(oc_schema::types::LocationRef {
                        directory: request.location.directory.clone(),
                        workspace_id: request.location.workspace_id.clone(),
                    }),
                );
            }
            let _ = self.changes.send(DomainChange {
                key,
                domain: domain.to_string(),
            });
            return Some(Ok(Value::Null));
        }
        match method {
            "tool.list" => Some(Ok(self.tool_list(&key).await)),
            "event.publish" => {
                let kind = request
                    .input
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let data = request.input.get("data").cloned().unwrap_or(json!({}));
                self.bus.publish(
                    &kind,
                    data,
                    Some(oc_schema::types::LocationRef {
                        directory: request.location.directory.clone(),
                        workspace_id: request.location.workspace_id.clone(),
                    }),
                );
                Some(Ok(Value::Null))
            }
            "rpc.call" => {
                let id = request
                    .input
                    .get("rpcID")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                // The built-in goal plugin's RPC.
                if id == crate::goal::RPC_ID && self.builtin_enabled(&key, crate::goal::PLUGIN_ID) {
                    let method = request
                        .input
                        .get("method")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let input = request.input.get("input").cloned().unwrap_or(Value::Null);
                    return Some(
                        crate::goal::rpc(&self.db, method, &input)
                            .map_err(|(kind, message)| ApiError::named(kind, message)),
                    );
                }
                // The built-in browser plugin's RPC.
                if id == crate::browser::RPC_ID
                    && self.builtin_enabled(&key, crate::browser::PLUGIN_ID)
                {
                    let method = request
                        .input
                        .get("method")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let input = request.input.get("input").cloned().unwrap_or(Value::Null);
                    let at = oc_schema::types::LocationRef {
                        directory: key.clone(),
                        workspace_id: request.location.workspace_id.clone(),
                    };
                    return Some(
                        self.browsers
                            .call(&key, &at, method, input, None)
                            .await
                            .map_err(|f| ApiError::named(f.kind, f.message)),
                    );
                }
                Some(Err(ApiError::named(
                    "rpc.unavailable",
                    format!("RPC is unavailable: {id}"),
                )))
            }
            _ => None,
        }
    }

    fn kv(&self) -> &oc_storage::Database {
        &self.db
    }
}
