//! `oc_server::TerminalBackend` for [`Engine`]: the pty, persistent PTY and shell operations,
//! as thin adapters over the `*_inherent` methods in the sibling modules.

use async_trait::async_trait;
use oc_server::generated::*;
use oc_server::{ApiError, RequestContext, TerminalBackend};

use super::helpers::pty_error;
use crate::engine::Engine;
use crate::util::conv;

#[async_trait]
impl TerminalBackend for Engine {
    async fn pty_list(
        &self,
        ctx: &RequestContext,
        req: PtyListRequest,
    ) -> Result<Vec<Pty>, ApiError> {
        self.pty_list_inherent(ctx, req).await
    }

    async fn pty_create(
        &self,
        ctx: &RequestContext,
        req: PtyCreateRequest,
    ) -> Result<Pty, ApiError> {
        self.pty_create_inherent(ctx, req).await
    }

    async fn pty_get(&self, ctx: &RequestContext, req: PtyGetRequest) -> Result<Pty, ApiError> {
        self.owned_pty(ctx, &req.pty_id).await?;
        conv(self.app.ptys.get(&req.pty_id).map_err(pty_error)?)
    }

    async fn pty_update(
        &self,
        ctx: &RequestContext,
        req: PtyUpdateRequest,
    ) -> Result<Pty, ApiError> {
        self.pty_update_inherent(ctx, req).await
    }

    async fn pty_remove(
        &self,
        ctx: &RequestContext,
        req: PtyRemoveRequest,
    ) -> Result<(), ApiError> {
        self.pty_remove_inherent(ctx, req).await
    }

    async fn pty_connect(
        &self,
        ctx: &RequestContext,
        req: oc_server::PtyAttachRequest,
    ) -> Result<oc_server::PtyAttachment, ApiError> {
        self.pty_connect_inherent(ctx, req).await
    }

    async fn experimental_persistent_pty_read(
        &self,
        ctx: &RequestContext,
        req: ExperimentalPersistentPtyReadRequest,
    ) -> Result<Option<PersistentPtyReadResult>, ApiError> {
        self.experimental_persistent_pty_read_inherent(ctx, req)
            .await
    }

    async fn experimental_persistent_pty_list(
        &self,
        ctx: &RequestContext,
        req: ExperimentalPersistentPtyListRequest,
    ) -> Result<Vec<PersistentPtyInfo>, ApiError> {
        self.experimental_persistent_pty_list_inherent(ctx, req)
            .await
    }

    async fn experimental_persistent_pty_create(
        &self,
        ctx: &RequestContext,
        req: ExperimentalPersistentPtyCreateRequest,
    ) -> Result<PersistentPtyInfo, ApiError> {
        self.experimental_persistent_pty_create_inherent(ctx, req)
            .await
    }

    async fn experimental_persistent_pty_shutdown(
        &self,
        ctx: &RequestContext,
        req: ExperimentalPersistentPtyShutdownRequest,
    ) -> Result<(), ApiError> {
        self.experimental_persistent_pty_shutdown_inherent(ctx, req)
            .await
    }

    async fn experimental_persistent_pty_handoff(
        &self,
        ctx: &RequestContext,
        req: ExperimentalPersistentPtyHandoffRequest,
    ) -> Result<ExperimentalPersistentPtyHandoffResponse, ApiError> {
        self.experimental_persistent_pty_handoff_inherent(ctx, req)
            .await
    }

    async fn experimental_persistent_pty_get(
        &self,
        ctx: &RequestContext,
        req: ExperimentalPersistentPtyGetRequest,
    ) -> Result<PersistentPtyInfo, ApiError> {
        self.experimental_persistent_pty_get_inherent(ctx, req)
            .await
    }

    async fn experimental_persistent_pty_update(
        &self,
        ctx: &RequestContext,
        req: ExperimentalPersistentPtyUpdateRequest,
    ) -> Result<PersistentPtyInfo, ApiError> {
        self.experimental_persistent_pty_update_inherent(ctx, req)
            .await
    }

    async fn experimental_persistent_pty_remove(
        &self,
        ctx: &RequestContext,
        req: ExperimentalPersistentPtyRemoveRequest,
    ) -> Result<(), ApiError> {
        self.experimental_persistent_pty_remove_inherent(ctx, req)
            .await
    }

    async fn experimental_persistent_pty_snapshot(
        &self,
        ctx: &RequestContext,
        req: ExperimentalPersistentPtySnapshotRequest,
    ) -> Result<PersistentPtySnapshot, ApiError> {
        self.experimental_persistent_pty_snapshot_inherent(ctx, req)
            .await
    }

    async fn experimental_persistent_pty_connect(
        &self,
        _ctx: &RequestContext,
        req: oc_server::PersistentPtyAttachRequest,
    ) -> Result<oc_server::PersistentPtyAttachment, ApiError> {
        crate::persistent::connect(self.persistent().await, req).await
    }

    async fn shell_list(
        &self,
        ctx: &RequestContext,
        req: ShellListRequest,
    ) -> Result<Vec<ShellInfo>, ApiError> {
        self.shell_list_inherent(ctx, req).await
    }

    async fn shell_create(
        &self,
        ctx: &RequestContext,
        req: ShellCreateRequest,
    ) -> Result<ShellInfo, ApiError> {
        self.shell_create_inherent(ctx, req).await
    }

    async fn shell_get(
        &self,
        ctx: &RequestContext,
        req: ShellGetRequest,
    ) -> Result<ShellInfo, ApiError> {
        self.shell_get_inherent(ctx, req).await
    }

    async fn shell_remove(
        &self,
        ctx: &RequestContext,
        req: ShellRemoveRequest,
    ) -> Result<(), ApiError> {
        self.shell_remove_inherent(ctx, req).await
    }

    async fn shell_output(
        &self,
        ctx: &RequestContext,
        req: ShellOutputRequest,
    ) -> Result<ShellOutputData, ApiError> {
        self.shell_output_inherent(ctx, req).await
    }
}
