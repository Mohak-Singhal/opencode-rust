//! VCS endpoints: init, metadata, base, branches and diff.

use oc_server::generated::{
    FileDiffInfo, VcsBase, VcsBaseRequest, VcsBranchList, VcsBranchListRequest, VcsDiffRequest,
    VcsGetRequest, VcsInfo, VcsInitRequest, VcsMode, VcsUntracked,
};
use oc_server::{ApiError, RequestContext};
use serde_json::json;

use crate::engine::Engine;
use crate::util::{conv, defect};

impl Engine {
    pub(super) async fn vcs_init_inherent(
        &self,
        ctx: &RequestContext,
        req: VcsInitRequest,
    ) -> Result<(), ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let provider = req.provider.unwrap_or_else(|| "git".into());
        let directory = loc.project_directory().to_path_buf();
        if !directory.is_dir() {
            return Err(
                ApiError::invalid_request("Project directory does not exist")
                    .with_field("location"),
            );
        }
        // The cached project can predate a repository created on disk (for example, a
        // freshly activated location whose worktree already contains `.git`). Upstream
        // checks the provider's live repository state and rejects a second init.
        if loc.vcs().is_some() || oc_core::project::has_vcs_root(&directory) {
            return Err(ApiError::conflict(
                "Project already has version control",
                Some(directory.display().to_string()),
            ));
        }
        let registry = self.app.plugins.vcs(&loc.key, loc.vcs()).await;
        let unavailable =
            || ApiError::service_unavailable("VCS initialization failed", Some(provider.clone()));
        match registry.get(&provider) {
            Some(p) if !p.has_init() => return Err(ApiError::vcs_init_not_supported(provider)),
            Some(p) => p
                .init(&oc_core::vcs::Scope::of(&loc.location))
                .await
                .map_err(|_| unavailable())?,
            None => {
                return Err(
                    ApiError::invalid_request("Unknown VCS provider").with_field("provider")
                );
            }
        }
        let resolved = oc_core::project::resolve_and_persist(&self.app.bus, &directory)
            .await
            .map_err(defect)?;
        if resolved.vcs.is_none() {
            return Err(ApiError::service_unavailable(
                "VCS initialization failed",
                Some(provider),
            ));
        }
        self.locations.evict(&ctx.location.directory).await;
        self.app
            .bus
            .publish("worktree.updated", json!({"projectID": resolved.id}), None);
        Ok(())
    }

    pub(super) async fn vcs_get_inherent(
        &self,
        ctx: &RequestContext,
        _req: VcsGetRequest,
    ) -> Result<VcsInfo, ApiError> {
        // The info of the last refresh (`current.info`); before the boot refresh, read it now.
        let loc = self.locations.get(&ctx.location.directory).await?;
        match loc.vcs_state.cached() {
            Some(info) => conv(info),
            None => conv(crate::vcs_watch::info(&self.app, &loc).await),
        }
    }

    pub(super) async fn vcs_base_inherent(
        &self,
        ctx: &RequestContext,
        _req: VcsBaseRequest,
    ) -> Result<Option<VcsBase>, ApiError> {
        let vcs = self.vcs(ctx).await?;
        match vcs.base().await {
            Ok(b) => b.map(conv).transpose(),
            Err(e) => Err(ApiError::service_unavailable(e.message, Some("vcs".into()))),
        }
    }

    pub(super) async fn vcs_branch_list_inherent(
        &self,
        ctx: &RequestContext,
        req: VcsBranchListRequest,
    ) -> Result<VcsBranchList, ApiError> {
        let vcs = self.vcs(ctx).await?;
        let limit = req.limit.unwrap_or(50).clamp(0, 100) as u64;
        Ok(vcs
            .branches(&oc_git::vcs::BranchOptions {
                search: req.search,
                limit: Some(limit),
            })
            .await)
    }

    pub(super) async fn vcs_diff_inherent(
        &self,
        ctx: &RequestContext,
        req: VcsDiffRequest,
    ) -> Result<Vec<FileDiffInfo>, ApiError> {
        let vcs = self.vcs(ctx).await?;
        let mode = match req.mode {
            VcsMode::Working => oc_git::vcs::Mode::Working,
            VcsMode::Branch => oc_git::vcs::Mode::Branch,
            VcsMode::Committed => oc_git::vcs::Mode::Committed,
        };
        let untracked = req.untracked.map(|untracked| match untracked {
            VcsUntracked::Files => oc_git::vcs::UntrackedMode::Files,
            VcsUntracked::Folders => oc_git::vcs::UntrackedMode::Folders,
        });
        match vcs
            .diff(
                mode,
                req.context.map(|c| c.max(0) as u64),
                req.base.as_deref(),
                untracked,
            )
            .await
        {
            Ok(rows) => conv(rows),
            Err(e) => Err(ApiError::service_unavailable(e.message, Some("vcs".into()))),
        }
    }
}
