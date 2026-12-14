//! `oc_server::WorkspaceBackend` for [`Engine`]: the filesystem, VCS, worktree, project, location and reference operations,
//! as thin adapters over the `*_inherent` methods in the sibling modules.

use async_trait::async_trait;
use oc_server::generated::*;
use oc_server::{ApiError, FsFile, FsReadRequest, RequestContext, WorkspaceBackend};

use crate::engine::Engine;
use crate::util::{conv, from_json};

#[async_trait]
impl WorkspaceBackend for Engine {
    async fn location_get(
        &self,
        ctx: &RequestContext,
        req: LocationGetRequest,
    ) -> Result<LocationPublicInfo, ApiError> {
        self.location_get_inherent(ctx, req).await
    }

    async fn location_reload(
        &self,
        _ctx: &RequestContext,
        _req: LocationReloadRequest,
    ) -> Result<(), ApiError> {
        self.locations.reload().await
    }

    async fn project_list(
        &self,
        ctx: &RequestContext,
        req: ProjectListRequest,
    ) -> Result<Vec<Project>, ApiError> {
        self.project_list_inherent(ctx, req).await
    }

    async fn project_update(
        &self,
        ctx: &RequestContext,
        req: ProjectUpdateRequest,
    ) -> Result<Project, ApiError> {
        self.project_update_inherent(ctx, req).await
    }

    async fn fs_read(&self, ctx: &RequestContext, req: FsReadRequest) -> Result<FsFile, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        crate::fs::blocking_read(move || crate::fs::read(&loc, &loc.key, &req.path)).await
    }

    async fn fs_list(
        &self,
        ctx: &RequestContext,
        req: FsListRequest,
    ) -> Result<Vec<FileSystemEntry>, ApiError> {
        self.fs_list_inherent(ctx, req).await
    }

    async fn fs_find(
        &self,
        ctx: &RequestContext,
        req: FsFindRequest,
    ) -> Result<Vec<FileSystemEntry>, ApiError> {
        self.fs_find_inherent(ctx, req).await
    }

    async fn experimental_fs_write(
        &self,
        ctx: &RequestContext,
        req: ExperimentalFsWriteRequest,
    ) -> Result<FileSystemWrite, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        from_json(crate::fs::write(&loc.key, &req.path, &req.body)?)
    }

    async fn experimental_fs_watch(
        &self,
        ctx: &RequestContext,
        req: ExperimentalFsWatchRequest,
    ) -> Result<(), ApiError> {
        self.experimental_fs_watch_inherent(ctx, req).await
    }

    async fn experimental_fs_unwatch(
        &self,
        ctx: &RequestContext,
        req: ExperimentalFsUnwatchRequest,
    ) -> Result<(), ApiError> {
        self.experimental_fs_unwatch_inherent(ctx, req).await
    }

    async fn reference_list(
        &self,
        ctx: &RequestContext,
        req: ReferenceListRequest,
    ) -> Result<Vec<ReferenceInfo>, ApiError> {
        self.reference_list_inherent(ctx, req).await
    }

    async fn worktree_create(
        &self,
        ctx: &RequestContext,
        req: WorktreeCreateRequest,
    ) -> Result<WorktreeInfo, ApiError> {
        self.worktree_create_inherent(ctx, req).await
    }

    async fn worktree_refresh(
        &self,
        ctx: &RequestContext,
        req: WorktreeRefreshRequest,
    ) -> Result<(), ApiError> {
        self.worktree_refresh_inherent(ctx, req).await
    }

    async fn worktree_remove(
        &self,
        ctx: &RequestContext,
        req: WorktreeRemoveRequest,
    ) -> Result<(), ApiError> {
        self.worktree_remove_inherent(ctx, req).await
    }

    async fn worktree_list(
        &self,
        ctx: &RequestContext,
        req: WorktreeListRequest,
    ) -> Result<WorktreeList, ApiError> {
        self.worktree_list_inherent(ctx, req).await
    }

    async fn vcs_init(&self, ctx: &RequestContext, req: VcsInitRequest) -> Result<(), ApiError> {
        self.vcs_init_inherent(ctx, req).await
    }

    async fn vcs_get(&self, ctx: &RequestContext, req: VcsGetRequest) -> Result<VcsInfo, ApiError> {
        self.vcs_get_inherent(ctx, req).await
    }

    async fn vcs_base(
        &self,
        ctx: &RequestContext,
        req: VcsBaseRequest,
    ) -> Result<Option<VcsBase>, ApiError> {
        self.vcs_base_inherent(ctx, req).await
    }

    async fn vcs_status(
        &self,
        ctx: &RequestContext,
        _req: VcsStatusRequest,
    ) -> Result<Vec<VcsFileStatus>, ApiError> {
        let vcs = self.vcs(ctx).await?;
        vcs.status().await.into_iter().map(conv).collect()
    }

    async fn vcs_branch_list(
        &self,
        ctx: &RequestContext,
        req: VcsBranchListRequest,
    ) -> Result<VcsBranchList, ApiError> {
        self.vcs_branch_list_inherent(ctx, req).await
    }

    async fn vcs_diff(
        &self,
        ctx: &RequestContext,
        req: VcsDiffRequest,
    ) -> Result<Vec<FileDiffInfo>, ApiError> {
        self.vcs_diff_inherent(ctx, req).await
    }
}
