//! Worktree endpoints (`worktree.*`).

use oc_server::generated::{
    WorktreeCreateRequest, WorktreeInfo, WorktreeList, WorktreeListRequest, WorktreeRefreshRequest,
    WorktreeRemoveRequest,
};
use oc_server::{ApiError, RequestContext};
use serde_json::{Value, json};

use crate::engine::Engine;
use crate::util::{defect, from_json};

use super::helpers::worktree_error;

impl Engine {
    pub(super) async fn worktree_create_inherent(
        &self,
        _ctx: &RequestContext,
        req: WorktreeCreateRequest,
    ) -> Result<WorktreeInfo, ApiError> {
        let b = req.body;
        let configured = self.worktree_parent(&b.project_id).await;
        let strategies = self.worktree_strategies(&b.project_id).await;
        let dir = oc_core::worktree::create(
            &self.app.bus,
            &self.app.global,
            &b.project_id,
            b.from.as_deref(),
            b.branch.as_deref(),
            b.directory.as_deref().map(std::path::Path::new),
            b.name.as_deref(),
            configured.as_deref(),
            &strategies,
        )
        .await
        .map_err(worktree_error)?;
        from_json(json!({"directory": dir.display().to_string()}))
    }

    pub(super) async fn worktree_refresh_inherent(
        &self,
        _ctx: &RequestContext,
        req: WorktreeRefreshRequest,
    ) -> Result<(), ApiError> {
        let strategies = self.worktree_strategies(&req.body.project_id).await;
        oc_core::worktree::refresh(&self.app.bus, &req.body.project_id, &strategies)
            .await
            .map_err(worktree_error)
    }

    pub(super) async fn worktree_remove_inherent(
        &self,
        _ctx: &RequestContext,
        req: WorktreeRemoveRequest,
    ) -> Result<(), ApiError> {
        let b = req.body;
        let strategies = self.worktree_strategies(&b.project_id).await;
        oc_core::worktree::remove(
            &self.app.bus,
            &b.project_id,
            &b.directory,
            b.force,
            &strategies,
        )
        .await
        .map_err(worktree_error)
    }

    pub(super) async fn worktree_list_inherent(
        &self,
        _ctx: &RequestContext,
        req: WorktreeListRequest,
    ) -> Result<WorktreeList, ApiError> {
        if oc_core::project::get(&self.app.bus, &req.project_id)
            .map_err(defect)?
            .is_none()
        {
            return Err(ApiError::project_not_found(req.project_id));
        }
        let rows: Vec<Value> = self
            .app
            .db
            .with(|c| {
                let mut s = c.prepare(
                    "SELECT directory, strategy FROM worktree WHERE project_id = ? ORDER BY time_created DESC, directory ASC",
                )?;

                s
                    .query_map([&req.project_id], |r| {
                        let mut v = json!({"directory": r.get::<_, String>(0)?});
                        if let Some(st) = r.get::<_, Option<String>>(1)? {
                            v["strategy"] = json!(st);
                        }
                        Ok(v)
                    })?
                    .collect()
            })
            .map_err(defect)?;
        rows.into_iter().map(from_json).collect()
    }
}
