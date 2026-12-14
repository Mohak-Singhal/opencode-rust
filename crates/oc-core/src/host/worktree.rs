//! Git worktree operations the host exposes to tools.

use super::CoreHost;
use oc_tools::host::*;
use serde_json::Value;

impl CoreHost {
    pub(super) async fn worktree_create(
        &self,
        project_id: &str,
        name: &str,
    ) -> Result<Value, String> {
        let strategies =
            crate::worktree::strategies(&self.app.plugins, &self.app.bus, project_id).await;
        let dir = crate::worktree::create(
            &self.app.bus,
            &self.app.global,
            project_id,
            None,
            None,
            None,
            Some(name),
            None,
            &strategies,
        )
        .await
        .map_err(|e| e.to_string())?;
        Ok(serde_json::json!({"directory": dir.display().to_string()}))
    }

    pub(super) async fn worktree_list(&self, project_id: &str) -> Result<Value, String> {
        crate::worktree::list(&self.app.bus, project_id)
            .map(Value::Array)
            .map_err(|e| e.to_string())
    }

    pub(super) async fn worktree_remove(
        &self,
        project_id: &str,
        directory: &str,
        force: bool,
    ) -> Result<(), WorktreeRemoveError> {
        let strategies =
            crate::worktree::strategies(&self.app.plugins, &self.app.bus, project_id).await;
        crate::worktree::remove(&self.app.bus, project_id, directory, force, &strategies)
            .await
            .map_err(|e| match e {
                crate::worktree::WorktreeError::InvalidDirectory(_) => {
                    WorktreeRemoveError::InvalidDirectory
                }
                crate::worktree::WorktreeError::Git {
                    force_required: Some(true),
                    ..
                } => WorktreeRemoveError::ForceRequired,
                other => WorktreeRemoveError::Other(other.to_string()),
            })
    }
}
