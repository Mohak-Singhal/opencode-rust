//! Persistent PTY endpoints (`experimental.persistent_pty.*`).

use oc_server::generated::{
    ExperimentalPersistentPtyCreateRequest, ExperimentalPersistentPtyGetRequest,
    ExperimentalPersistentPtyHandoffRequest, ExperimentalPersistentPtyHandoffResponse,
    ExperimentalPersistentPtyListRequest, ExperimentalPersistentPtyReadRequest,
    ExperimentalPersistentPtyRemoveRequest, ExperimentalPersistentPtyShutdownRequest,
    ExperimentalPersistentPtySnapshotRequest, ExperimentalPersistentPtyUpdateRequest,
    PersistentPtyInfo, PersistentPtyReadResult, PersistentPtySnapshot,
};
use oc_server::{ApiError, RequestContext};

use crate::engine::Engine;
use crate::util::conv;

use super::helpers::persistent_error;

impl Engine {
    pub(super) async fn experimental_persistent_pty_read_inherent(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalPersistentPtyReadRequest,
    ) -> Result<Option<PersistentPtyReadResult>, ApiError> {
        let pty = self.persistent().await;
        pty.read(&req.session_id, req.lines)
            .await
            .map_err(persistent_error)?
            .map(conv)
            .transpose()
    }

    pub(super) async fn experimental_persistent_pty_list_inherent(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalPersistentPtyListRequest,
    ) -> Result<Vec<PersistentPtyInfo>, ApiError> {
        let pty = self.persistent().await;
        pty.list(Some(&req.session_id))
            .await
            .map_err(persistent_error)?
            .into_iter()
            .map(conv)
            .collect()
    }

    pub(super) async fn experimental_persistent_pty_create_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalPersistentPtyCreateRequest,
    ) -> Result<PersistentPtyInfo, ApiError> {
        let pty = self.persistent().await;
        let mut input: oc_persistent_pty::types::CreateInput = conv(req.body)?;
        if input.command.is_none() {
            let dir = self
                .session(&req.session_id)
                .map(|s| s.location.directory)
                .unwrap_or_else(|_| ctx.location.directory.clone());
            if let Ok(loc) = self.locations.get(&dir).await {
                input.command = oc_config::fold::shell(&loc.location.entries).map(str::to_string);
            }
        }
        conv(
            pty.create(&req.session_id, input)
                .await
                .map_err(persistent_error)?,
        )
    }

    pub(super) async fn experimental_persistent_pty_shutdown_inherent(
        &self,
        _ctx: &RequestContext,
        _req: ExperimentalPersistentPtyShutdownRequest,
    ) -> Result<(), ApiError> {
        self.persistent()
            .await
            .shutdown()
            .await
            .map_err(persistent_error)
    }

    pub(super) async fn experimental_persistent_pty_handoff_inherent(
        &self,
        _ctx: &RequestContext,
        _req: ExperimentalPersistentPtyHandoffRequest,
    ) -> Result<ExperimentalPersistentPtyHandoffResponse, ApiError> {
        let handoff = self.prepare_pty_handoff().await.map_err(persistent_error)?;
        Ok(ExperimentalPersistentPtyHandoffResponse {
            handoff: handoff.map(conv).transpose()?,
        })
    }

    pub(super) async fn experimental_persistent_pty_get_inherent(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalPersistentPtyGetRequest,
    ) -> Result<PersistentPtyInfo, ApiError> {
        conv(
            self.persistent()
                .await
                .get(&req.pty_id)
                .await
                .map_err(persistent_error)?,
        )
    }

    pub(super) async fn experimental_persistent_pty_update_inherent(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalPersistentPtyUpdateRequest,
    ) -> Result<PersistentPtyInfo, ApiError> {
        let pty = self.persistent().await;
        if let Some(size) = &req.body.size {
            pty.resize(
                &req.pty_id,
                size.cols.max(0) as u64,
                size.rows.max(0) as u64,
                req.body.attachment_id.as_deref(),
            )
            .await
            .map_err(persistent_error)?;
        }
        // `title` absent: no rename; a string sets the user title and null clears it.
        match &req.body.title {
            None => conv(pty.get(&req.pty_id).await.map_err(persistent_error)?),
            Some(title) => conv(
                pty.rename(&req.pty_id, title.as_deref())
                    .await
                    .map_err(persistent_error)?,
            ),
        }
    }

    pub(super) async fn experimental_persistent_pty_remove_inherent(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalPersistentPtyRemoveRequest,
    ) -> Result<(), ApiError> {
        self.persistent()
            .await
            .remove(&req.pty_id)
            .await
            .map_err(persistent_error)
    }

    pub(super) async fn experimental_persistent_pty_snapshot_inherent(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalPersistentPtySnapshotRequest,
    ) -> Result<PersistentPtySnapshot, ApiError> {
        conv(
            self.persistent()
                .await
                .snapshot(&req.pty_id)
                .await
                .map_err(persistent_error)?,
        )
    }
}
