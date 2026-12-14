//! `AppHost`, the `Host` implementation backed by the app.

use std::sync::Arc;

use async_trait::async_trait;
use futures::stream::BoxStream;
use serde_json::Value;

use super::{Host, Synthetic, SyntheticError};

// ---- the server's host --------------------------------------------------------------------------

/// The watches' host on an [`crate::app::App`]: its sessions, the plugin storage of `opencode.provider.opencode`
/// and the system clock.
pub struct AppHost {
    pub(super) app: std::sync::Weak<crate::app::App>,
    pub(super) db: oc_storage::Database,
    pub(super) bus: crate::bus::Bus,
    pub(super) namespace: String,
    pub(super) user_agent: String,
}

impl AppHost {
    pub fn new(app: &Arc<crate::app::App>, user_agent: String) -> Arc<Self> {
        Arc::new(AppHost {
            app: Arc::downgrade(app),
            db: app.db.clone(),
            bus: app.bus.clone(),
            namespace: oc_plugin::storage::namespace(crate::console::config::PLUGIN_ID),
            user_agent,
        })
    }
}

#[async_trait]
impl Host for AppHost {
    async fn session_exists(&self, session_id: &str) -> Result<bool, String> {
        self.db
            .session_get(session_id)
            .map(|s| s.is_some())
            .map_err(|e| e.to_string())
    }

    async fn synthetic(&self, input: Synthetic) -> Result<(), SyntheticError> {
        let Some(app) = self.app.upgrade() else {
            return Err(SyntheticError::Other("The server is shutting down".into()));
        };
        let session_id = input.session_id.clone();
        let admitted = app
            .sessions
            .synthetic(
                &session_id,
                Some(input.id.clone()),
                input.text,
                input.description,
                Some(input.metadata),
                Some(oc_schema::event::Delivery::Steer),
            )
            .await;
        match admitted {
            Ok(_) => {}
            Err(crate::session::SessionError::PromptConflict(_)) => {
                return Err(SyntheticError::Conflict);
            }
            Err(crate::session::SessionError::Other(e))
                if e.chain().any(|c| {
                    matches!(
                        c.downcast_ref::<oc_storage::projector::ProjectError>(),
                        Some(oc_storage::projector::ProjectError::LifecycleConflict(_))
                    )
                }) =>
            {
                return Err(SyntheticError::Conflict);
            }
            Err(e) => return Err(SyntheticError::Other(e.to_string())),
        }
        if input.resume != Some(false)
            && app
                .sessions
                .get(&session_id)
                .is_ok_and(|s| s.revert.is_none())
            && let Some(coordinator) = app.coordinator.get()
        {
            coordinator.wake(&session_id, crate::inbox::Scope::Input);
        }
        Ok(())
    }

    fn storage_get(&self, key: &str) -> Option<Value> {
        self.db
            .kv_get(&format!("{}{key}", self.namespace))
            .ok()
            .flatten()
    }

    fn storage_set(&self, key: &str, value: Value) {
        if let Err(error) = self.db.kv_set(&format!("{}{key}", self.namespace), &value) {
            tracing::warn!(%error, "failed to store a Console watch record");
        }
    }

    fn storage_remove(&self, key: &str) {
        let _ = self.db.kv_remove(&format!("{}{key}", self.namespace));
    }

    fn storage_scan(&self, prefix: &str, limit: usize) -> Vec<(String, Value)> {
        let full = format!("{}{prefix}", self.namespace);
        let (entries, _) = self
            .db
            .kv_scan(&full, None, Some(limit))
            .unwrap_or_default();
        entries
            .into_iter()
            .filter_map(|(k, v)| Some((k.strip_prefix(&self.namespace)?.to_string(), v)))
            .collect()
    }

    fn now(&self) -> i64 {
        oc_schema::id::now_ms() as i64
    }

    fn session_deleted(&self) -> BoxStream<'static, String> {
        let receiver = self.bus.subscribe();
        Box::pin(futures::stream::unfold(
            receiver,
            |mut receiver| async move {
                loop {
                    match receiver.recv().await {
                        Ok(event) if event.kind == "session.deleted" => {
                            if let Some(id) = event.data.get("sessionID").and_then(Value::as_str) {
                                return Some((id.to_string(), receiver));
                            }
                        }
                        Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                    }
                }
            },
        ))
    }

    fn user_agent(&self) -> String {
        self.user_agent.clone()
    }
}
