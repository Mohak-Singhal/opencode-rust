//! `oc_server::ExperimentalBackend` for [`Engine`]: the experimental operations,
//! as thin adapters over the `*_inherent` methods in the sibling modules.

use async_trait::async_trait;
use oc_server::generated::*;
use oc_server::{ApiError, ExperimentalBackend, RequestContext, SkillFileRequest};

use crate::engine::Engine;

#[async_trait]
impl ExperimentalBackend for Engine {
    async fn experimental_skill_file(
        &self,
        ctx: &RequestContext,
        req: SkillFileRequest,
    ) -> Result<bytes::Bytes, ApiError> {
        self.skill_file(ctx, req).await
    }

    async fn experimental_job_list(
        &self,
        ctx: &RequestContext,
        req: ExperimentalJobListRequest,
    ) -> Result<Vec<JobInfo>, ApiError> {
        self.experimental_job_list_inherent(ctx, req).await
    }

    /// `job.cancel` (2.4.1 / 2.6.7): cancels a running job, interrupting the work it started; with `quiet=true`,
    /// suppresses the cancelled completion notice and removes its background outbox row. A finished or unknown job
    /// is left alone.
    async fn experimental_job_cancel(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalJobCancelRequest,
    ) -> Result<(), ApiError> {
        self.app
            .jobs
            .cancel_unlocated_with_quiet(&req.id, req.quiet.unwrap_or(false));
        Ok(())
    }

    async fn experimental_media_get(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMediaGetRequest,
    ) -> Result<oc_server::MediaBlob, ApiError> {
        self.experimental_media_get_inherent(ctx, req).await
    }

    async fn experimental_artifacts_providers(
        &self,
        ctx: &RequestContext,
        req: ExperimentalArtifactsProvidersRequest,
    ) -> Result<Vec<ArtifactProvider>, ApiError> {
        self.experimental_artifacts_providers_inherent(ctx, req)
            .await
    }

    async fn experimental_secret_list(
        &self,
        _ctx: &RequestContext,
        _req: ExperimentalSecretListRequest,
    ) -> Result<Vec<EnvSecretSummary>, ApiError> {
        // Removed in upstream v2.6.7: answer like an unknown route (empty 404 after auth).
        Err(ApiError::Empty(axum::http::StatusCode::NOT_FOUND))
    }

    async fn experimental_secret_set(
        &self,
        _ctx: &RequestContext,
        _req: ExperimentalSecretSetRequest,
    ) -> Result<EnvSecretSummary, ApiError> {
        // Removed in upstream v2.6.7: answer like an unknown route (empty 404 after auth).
        Err(ApiError::Empty(axum::http::StatusCode::NOT_FOUND))
    }

    async fn experimental_secret_remove(
        &self,
        _ctx: &RequestContext,
        _req: ExperimentalSecretRemoveRequest,
    ) -> Result<(), ApiError> {
        // Removed in upstream v2.6.7: answer like an unknown route (empty 404 after auth).
        Err(ApiError::Empty(axum::http::StatusCode::NOT_FOUND))
    }

    async fn experimental_artifacts_list(
        &self,
        ctx: &RequestContext,
        req: ExperimentalArtifactsListRequest,
    ) -> Result<Vec<ArtifactInfo>, ApiError> {
        self.experimental_artifacts_list_inherent(ctx, req).await
    }

    async fn experimental_artifacts_create(
        &self,
        ctx: &RequestContext,
        req: ExperimentalArtifactsCreateRequest,
    ) -> Result<ArtifactInfo, ApiError> {
        self.experimental_artifacts_create_inherent(ctx, req).await
    }

    async fn experimental_artifacts_get(
        &self,
        ctx: &RequestContext,
        req: ExperimentalArtifactsGetRequest,
    ) -> Result<ArtifactContent, ApiError> {
        self.experimental_artifacts_get_inherent(ctx, req).await
    }

    async fn experimental_artifacts_update(
        &self,
        ctx: &RequestContext,
        req: ExperimentalArtifactsUpdateRequest,
    ) -> Result<ArtifactInfo, ApiError> {
        self.experimental_artifacts_update_inherent(ctx, req).await
    }

    async fn experimental_artifacts_delete(
        &self,
        ctx: &RequestContext,
        req: ExperimentalArtifactsDeleteRequest,
    ) -> Result<(), ApiError> {
        self.experimental_artifacts_delete_inherent(ctx, req).await
    }

    async fn experimental_artifacts_view(
        &self,
        ctx: &RequestContext,
        req: oc_server::backend::ArtifactViewRequest,
    ) -> Result<oc_server::backend::ArtifactView, ApiError> {
        self.experimental_artifacts_view_inherent(ctx, req).await
    }

    async fn experimental_automation_create(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalAutomationCreateRequest,
    ) -> Result<AutomationInfo, ApiError> {
        self.automation_create(&req.body).await
    }

    async fn experimental_automation_list(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalAutomationListRequest,
    ) -> Result<Vec<AutomationInfo>, ApiError> {
        self.automation_list(&req).await
    }

    async fn experimental_automation_get(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalAutomationGetRequest,
    ) -> Result<AutomationInfo, ApiError> {
        self.automation_get(&req.automation_id).await
    }

    async fn experimental_automation_pause(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalAutomationPauseRequest,
    ) -> Result<AutomationInfo, ApiError> {
        self.automation_pause(&req.automation_id).await
    }

    async fn experimental_automation_resume(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalAutomationResumeRequest,
    ) -> Result<AutomationInfo, ApiError> {
        self.automation_resume(&req.automation_id).await
    }

    async fn experimental_automation_run(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalAutomationRunRequest,
    ) -> Result<AutomationInfo, ApiError> {
        self.automation_run(&req.automation_id).await
    }

    async fn experimental_automation_update(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalAutomationUpdateRequest,
    ) -> Result<AutomationInfo, ApiError> {
        self.automation_update(&req.automation_id, req.body).await
    }

    async fn experimental_automation_delete(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalAutomationDeleteRequest,
    ) -> Result<(), ApiError> {
        self.automation_delete(&req.automation_id).await
    }

    async fn experimental_blob_list(
        &self,
        ctx: &RequestContext,
        req: ExperimentalBlobListRequest,
    ) -> Result<BlobListResponse, ApiError> {
        self.blob_list(ctx, req).await
    }

    async fn experimental_blob_create(
        &self,
        ctx: &RequestContext,
        req: ExperimentalBlobCreateRequest,
    ) -> Result<BlobInfo, ApiError> {
        self.blob_create(ctx, req).await
    }

    async fn experimental_blob_get(
        &self,
        ctx: &RequestContext,
        req: ExperimentalBlobGetRequest,
    ) -> Result<BlobInfo, ApiError> {
        self.blob_get(ctx, req).await
    }

    async fn experimental_blob_content(
        &self,
        ctx: &RequestContext,
        req: ExperimentalBlobContentRequest,
    ) -> Result<oc_server::BlobFile, ApiError> {
        self.blob_content(ctx, req).await
    }

    async fn experimental_blob_update(
        &self,
        ctx: &RequestContext,
        req: ExperimentalBlobUpdateRequest,
    ) -> Result<BlobInfo, ApiError> {
        self.blob_update(ctx, req).await
    }

    async fn experimental_blob_remove(
        &self,
        ctx: &RequestContext,
        req: ExperimentalBlobRemoveRequest,
    ) -> Result<(), ApiError> {
        self.blob_remove(ctx, req).await
    }

    async fn experimental_browser_tunnel(
        &self,
        ctx: &RequestContext,
        req: oc_server::BrowserTunnelRequest,
    ) -> Result<Box<dyn oc_server::BrowserTunnelSession>, ApiError> {
        self.experimental_browser_tunnel_inherent(ctx, req).await
    }

    async fn experimental_machine_link(
        &self,
        _ctx: &RequestContext,
        _req: ExperimentalMachineLinkRequest,
    ) -> Result<bool, ApiError> {
        // Non-upgrade requests or requests with the flag off answer like an unknown route: an empty 404 after auth.
        Err(ApiError::Empty(axum::http::StatusCode::NOT_FOUND))
    }

    async fn experimental_machine_link_ws(
        &self,
        ctx: &RequestContext,
    ) -> Result<Box<dyn oc_server::MachineLinkSession>, ApiError> {
        self.experimental_machine_link_ws_inherent(ctx).await
    }

    async fn experimental_machine_list(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMachineListRequest,
    ) -> Result<Vec<MachineInfo>, ApiError> {
        self.experimental_machine_list_inherent(ctx, req).await
    }

    async fn experimental_machine_add(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMachineAddRequest,
    ) -> Result<MachineInvite, ApiError> {
        self.experimental_machine_add_inherent(ctx, req).await
    }

    async fn experimental_machine_remove(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMachineRemoveRequest,
    ) -> Result<(), ApiError> {
        self.experimental_machine_remove_inherent(ctx, req).await
    }

    async fn experimental_push_get(
        &self,
        _ctx: &RequestContext,
        _req: ExperimentalPushGetRequest,
    ) -> Result<PushInfo, ApiError> {
        crate::push::get(self)
    }

    async fn experimental_push_device_register(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalPushDeviceRegisterRequest,
    ) -> Result<PushRegistered, ApiError> {
        crate::push::register(self, req.device_id, req.body)
    }

    async fn experimental_push_device_remove(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalPushDeviceRemoveRequest,
    ) -> Result<(), ApiError> {
        crate::push::remove(self, req.device_id)
    }

    async fn experimental_push_device_update(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalPushDeviceUpdateRequest,
    ) -> Result<PushDevice, ApiError> {
        crate::push::update(self, req.device_id, req.body)
    }

    async fn experimental_push_device_session_set(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalPushDeviceSessionSetRequest,
    ) -> Result<PushBell, ApiError> {
        crate::push::set_device_bell(self, req.device_id, req.session_id, req.body)
    }

    async fn experimental_push_device_session_remove(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalPushDeviceSessionRemoveRequest,
    ) -> Result<(), ApiError> {
        crate::push::remove_device_bell(self, req.device_id, req.session_id)
    }

    async fn experimental_push_session_set(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalPushSessionSetRequest,
    ) -> Result<PushBell, ApiError> {
        crate::push::set_session_bell(self, req.session_id, req.body)
    }

    async fn experimental_push_session_remove(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalPushSessionRemoveRequest,
    ) -> Result<(), ApiError> {
        crate::push::remove_session_bell(self, req.session_id)
    }

    async fn experimental_push_settings_set(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalPushSettingsSetRequest,
    ) -> Result<PushSettings, ApiError> {
        crate::push::set_settings(self, req.body)
    }

    async fn experimental_space_write(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalSpaceWriteRequest,
    ) -> Result<ExperimentalSpaceWriteResponse, ApiError> {
        crate::space::write(self, req.body).await
    }

    async fn experimental_space_sync(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalSpaceSyncRequest,
    ) -> Result<ExperimentalSpaceSyncResponse, ApiError> {
        crate::space::sync(self, req.body)
    }

    async fn experimental_space_subscribe(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalSpaceSubscribeRequest,
    ) -> Result<(), ApiError> {
        crate::space::subscribe(self, req.body)
    }

    async fn experimental_space_unsubscribe(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalSpaceUnsubscribeRequest,
    ) -> Result<(), ApiError> {
        crate::space::unsubscribe(self, req.body)
    }

    async fn experimental_space_reset(
        &self,
        _ctx: &RequestContext,
        _req: ExperimentalSpaceResetRequest,
    ) -> Result<(), ApiError> {
        crate::space::reset(self)
    }

    async fn experimental_machine_update(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMachineUpdateRequest,
    ) -> Result<MachineUpdateResult, ApiError> {
        self.experimental_machine_update_inherent(ctx, req).await
    }

    async fn experimental_machine_file_ticket(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMachineFileTicketRequest,
    ) -> Result<MachineFileTicket, ApiError> {
        self.experimental_machine_file_ticket_inherent(ctx, req)
            .await
    }

    async fn experimental_machine_file_read(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMachineFileReadRequest,
    ) -> Result<oc_server::MachineFile, ApiError> {
        self.experimental_machine_file_read_inherent(ctx, req).await
    }

    async fn experimental_machine_file_list(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMachineFileListRequest,
    ) -> Result<Vec<MachineFileEntry>, ApiError> {
        self.experimental_machine_file_list_inherent(ctx, req).await
    }

    async fn experimental_location_scratch(
        &self,
        ctx: &RequestContext,
        _req: ExperimentalLocationScratchRequest,
    ) -> Result<LocationPublicRef, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        if !oc_config::flag::enabled(&loc.location.entries, "no_project") {
            return Err(ApiError::forbidden("No project is disabled"));
        }
        let dir = self
            .app
            .global
            .data
            .join("scratch")
            .join(oc_schema::id::create(false, None));
        let mut builder = tokio::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            builder.mode(0o700);
        }
        builder
            .create(&dir)
            .await
            .map_err(|e| ApiError::defect(format!("Failed to create scratch directory: {e}")))?;
        let canonical = tokio::fs::canonicalize(&dir).await.unwrap_or(dir);
        Ok(LocationPublicRef {
            directory: canonical.display().to_string(),
        })
    }
}
