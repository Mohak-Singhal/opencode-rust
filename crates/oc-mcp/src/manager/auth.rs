//! MCP manager auth operations.

use serde_json::Value;

use crate::config::ServerConfig;
use crate::oauth::{self, AuthorizeHandle, AuthorizeOptions};
use crate::types::Status;

use super::{ManagerError, McpManager};

impl McpManager {
    // ---- OAuth -------------------------------------------------------------------------------

    /// Starts the interactive OAuth flow for a remote server (`authorize`).
    pub async fn auth_start(&self, server: &str) -> Result<AuthorizeHandle, ManagerError> {
        let entry = self.require(server)?;
        let (ServerConfig::Remote(remote), Some(integration_id)) =
            (&entry.config, &entry.integration_id)
        else {
            return Err(ManagerError::Other(format!(
                "MCP server \"{server}\" is not an OAuth-capable remote server"
            )));
        };
        oauth::authorize(AuthorizeOptions {
            name: server.to_string(),
            config: remote.clone(),
            integration_id: integration_id.clone(),
            method_id: integration_id.clone(),
            credentials: self.inner.options.credentials.clone(),
        })
        .await
        .map_err(|e| ManagerError::Other(e.to_string()))
    }

    /// Stores a credential produced by [`AuthorizeHandle::wait`]: the new row keeps the previous
    /// label (default: the server name); older rows are removed after it is stored. Then
    /// reconnects the server. Returns the new credential id.
    pub async fn auth_finish(
        &self,
        server: &str,
        credential: Value,
    ) -> Result<String, ManagerError> {
        let entry = self.require(server)?;
        let Some(integration_id) = entry.integration_id.clone() else {
            return Err(ManagerError::Other(format!(
                "MCP server \"{server}\" is not an OAuth-capable remote server"
            )));
        };
        let Some(store) = self.inner.options.credentials.clone() else {
            return Err(ManagerError::Other("No credential store configured".into()));
        };
        let previous = store
            .list(&integration_id)
            .await
            .map_err(|e| ManagerError::Other(e.to_string()))?;
        let label = previous
            .last()
            .map(|p| p.label.clone())
            .unwrap_or_else(|| server.to_string());
        let id = store
            .create(&integration_id, &label, credential)
            .await
            .map_err(|e| ManagerError::Other(e.to_string()))?;
        for old in previous {
            store
                .remove(&old.id)
                .await
                .map_err(|e| ManagerError::Other(e.to_string()))?;
        }
        self.credential_switched(&integration_id).await;
        Ok(id)
    }

    /// Removes every stored credential of the server's integration; returns how many were removed.
    pub async fn logout(&self, server: &str) -> Result<usize, ManagerError> {
        let entry = self.require(server)?;
        let (Some(integration_id), Some(store)) = (
            entry.integration_id.clone(),
            self.inner.options.credentials.clone(),
        ) else {
            return Ok(0);
        };
        let rows = store
            .list(&integration_id)
            .await
            .map_err(|e| ManagerError::Other(e.to_string()))?;
        for row in &rows {
            store
                .remove(&row.id)
                .await
                .map_err(|e| ManagerError::Other(e.to_string()))?;
        }
        if !rows.is_empty() {
            self.credential_switched(&integration_id).await;
        }
        Ok(rows.len())
    }

    /// `Credential.Event.Switched` for an integration this registry owns: restart the server
    /// (unless disabled) so a login takes effect without a restart.
    pub async fn credential_switched(&self, integration_id: &str) {
        let name = self
            .inner
            .entries
            .lock()
            .iter()
            .find(|(_, e)| e.integration_id.as_deref() == Some(integration_id))
            .map(|(n, _)| n.clone());
        let Some(name) = name else { return };
        let _guard = self.inner.locks.lock(&name).await;
        let Some(entry) = self.entry(&name) else {
            return;
        };
        if entry.integration_id.as_deref() != Some(integration_id)
            || entry.status() == Status::Disabled
        {
            return;
        }
        entry.conn().stop().await;
        entry.conn().start().await;
    }
}
