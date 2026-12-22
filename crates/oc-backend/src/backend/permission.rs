//! Permission endpoints: pending requests, saved rules and per-session permission requests.

use oc_server::generated::{
    PermissionReply, PermissionRequest, PermissionRequestListRequest, PermissionSavedInfo,
    PermissionSavedListRequest, PermissionSavedUpdateRequest, SessionPermissionCreateData,
    SessionPermissionCreateRequest, SessionPermissionGetRequest, SessionPermissionListRequest,
    SessionPermissionReplyRequest,
};
use oc_server::{ApiError, RequestContext};

use crate::engine::Engine;
use crate::store;
use crate::util::{conv, defect, from_json};

impl Engine {
    pub(super) async fn permission_request_list_inherent(
        &self,
        ctx: &RequestContext,
        _req: PermissionRequestListRequest,
    ) -> Result<Vec<PermissionRequest>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        // Permission services are per location upstream: keep requests of sessions located here.
        let here = self.locations.canonical_of(&loc.key);
        self.app
            .permissions
            .list()
            .into_iter()
            .filter(|r| {
                self.app
                    .db
                    .session_get(&r.session_id)
                    .ok()
                    .flatten()
                    .is_some_and(|s| self.locations.canonical_of(&s.location.directory) == here)
            })
            .map(conv)
            .collect()
    }

    pub(super) async fn permission_saved_list_inherent(
        &self,
        ctx: &RequestContext,
        req: PermissionSavedListRequest,
    ) -> Result<Vec<PermissionSavedInfo>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let project = req
            .project_id
            .unwrap_or_else(|| loc.project_id().to_string());
        store::saved_permissions(&self.app.db, Some(&project))
            .map_err(defect)?
            .into_iter()
            .map(from_json)
            .collect()
    }

    pub(super) async fn permission_saved_update_inherent(
        &self,
        _ctx: &RequestContext,
        req: PermissionSavedUpdateRequest,
    ) -> Result<PermissionSavedInfo, ApiError> {
        let body = req.body;
        match store::update_saved_permission(
            &self.app.db,
            &req.id,
            body.action.as_deref(),
            body.resource.as_deref(),
        )
        .map_err(defect)?
        {
            store::SavedUpdate::Updated(v) => from_json(v),
            store::SavedUpdate::NotFound => Err(ApiError::permission_saved_not_found(req.id)),
            store::SavedUpdate::Conflict(action, resource) => Err(ApiError::conflict(
                format!("A saved permission already allows {action} for {resource}"),
                Some(req.id),
            )),
        }
    }

    pub(super) async fn session_permission_create_inherent(
        &self,
        _ctx: &RequestContext,
        req: SessionPermissionCreateRequest,
    ) -> Result<SessionPermissionCreateData, ApiError> {
        self.session_scope(&req.session_id).await?;
        let b = req.body;
        let input = oc_core::permission::AssertInput {
            id: b.id,
            session_id: req.session_id.clone(),
            action: b.action,
            resources: b.resources,
            save: b.save,
            metadata: b.metadata.map(conv).transpose()?,
            source: b.source.map(conv).transpose()?,
            agent: b.agent,
        };
        let (id, effect) = self.app.permissions.ask(input).await;
        Ok(SessionPermissionCreateData {
            id,
            effect: conv(effect)?,
        })
    }

    pub(super) async fn session_permission_list_inherent(
        &self,
        _ctx: &RequestContext,
        req: SessionPermissionListRequest,
    ) -> Result<Vec<PermissionRequest>, ApiError> {
        let session = self.session(&req.session_id)?;
        // Pending permissions live in memory, so a session without live capabilities has none.
        // Listing must not boot its location: clients poll whole subagent trees, including
        // deleted worktrees.
        if !self.locations.is_live(&session.location.directory) {
            return Ok(Vec::new());
        }
        self.app
            .permissions
            .for_session(&req.session_id)
            .into_iter()
            .map(conv)
            .collect()
    }

    pub(super) async fn session_permission_get_inherent(
        &self,
        _ctx: &RequestContext,
        req: SessionPermissionGetRequest,
    ) -> Result<PermissionRequest, ApiError> {
        self.session_scope(&req.session_id).await?;
        match self.app.permissions.get(&req.request_id) {
            Some(r) if r.session_id == req.session_id => conv(r),
            _ => Err(ApiError::permission_not_found(req.request_id)),
        }
    }

    pub(super) async fn session_permission_reply_inherent(
        &self,
        _ctx: &RequestContext,
        req: SessionPermissionReplyRequest,
    ) -> Result<(), ApiError> {
        self.session_scope(&req.session_id).await?;
        match self.app.permissions.get(&req.request_id) {
            Some(r) if r.session_id == req.session_id => {}
            _ => return Err(ApiError::permission_not_found(req.request_id)),
        }
        let reply = match req.body.decision {
            PermissionReply::Once => oc_core::permission::Reply::Once,
            PermissionReply::Always => oc_core::permission::Reply::Always,
            PermissionReply::Reject => oc_core::permission::Reply::Reject,
        };
        self.app
            .permissions
            .reply(&req.request_id, reply, req.body.message)
            .await
            .map_err(|_| ApiError::permission_not_found(&req.request_id))
    }
}
