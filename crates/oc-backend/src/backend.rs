//! `impl oc_server::Backend for Engine` — one method per operationId.
//!
//! The trait impl is a thin protocol adapter: endpoints with more than a line or two of logic
//! delegate to `*_inherent` methods on [`Engine`] in the per-domain submodules below.

use async_trait::async_trait;
use oc_server::generated::*;
use oc_server::{
    ApiError, Backend, EventSubscribeRequest, EventSubscription, FsFile, FsReadRequest,
    RequestContext, SessionListRequest, SessionLogStream, SessionMessageListRequest,
    SkillFileRequest,
};
use serde_json::Value;

use crate::engine::Engine;
use crate::store;
use crate::util::{conv, defect, from_json};

mod artifact;
mod commands;
mod config;
mod credential;
mod diagnostics;
mod engine;
mod events;
mod files;
mod form;
mod generate;
mod helpers;
mod integration;
mod location;
mod machine;
mod mcp;
mod model;
mod permission;
mod persistent_pty;
mod plugin;
mod project;
mod pty;
mod remote_access;
mod rpc;
mod session;
mod shell;
mod transport;
mod tunnel;
mod vcs;
mod websearch;
mod worktree;

use helpers::pty_error;

/// Not available until oc-core grows the service (documented in README).
fn unavailable(service: &str) -> ApiError {
    ApiError::service_unavailable(
        format!("{service} is not available in this server yet"),
        Some(service.to_string()),
    )
}

#[async_trait]
impl Backend for Engine {
    fn set_code_mode_api(&self, api: std::sync::Weak<oc_tools::host::CodeModeApiHandler>) {
        self.app.set_code_mode_api(api);
    }

    async fn remote_access_denied(&self) -> Result<Option<String>, ApiError> {
        self.remote_access_denied_inherent().await
    }

    // ---- location / agent ---------------------------------------------------------------------

    async fn experimental_skill_file(
        &self,
        ctx: &RequestContext,
        req: SkillFileRequest,
    ) -> Result<bytes::Bytes, ApiError> {
        self.skill_file(ctx, req).await
    }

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

    async fn agent_list(
        &self,
        ctx: &RequestContext,
        req: AgentListRequest,
    ) -> Result<Vec<AgentInfo>, ApiError> {
        self.agent_list_inherent(ctx, req).await
    }

    async fn agent_get(
        &self,
        ctx: &RequestContext,
        req: AgentGetRequest,
    ) -> Result<AgentInfo, ApiError> {
        self.agent_get_inherent(ctx, req).await
    }

    // ---- plugin -------------------------------------------------------------------------------

    async fn plugin_list(
        &self,
        ctx: &RequestContext,
        req: PluginListRequest,
    ) -> Result<Vec<PluginInfo>, ApiError> {
        self.plugin_list_inherent(ctx, req).await
    }

    async fn plugin_check(
        &self,
        ctx: &RequestContext,
        req: PluginCheckRequest,
    ) -> Result<Vec<PluginInfo>, ApiError> {
        self.plugin_check_inherent(ctx, req).await
    }

    async fn plugin_update(
        &self,
        ctx: &RequestContext,
        req: PluginUpdateRequest,
    ) -> Result<(), ApiError> {
        self.plugin_update_inherent(ctx, req).await
    }

    // ---- session -----------------------------------------------------------------------------

    async fn session_list(
        &self,
        ctx: &RequestContext,
        req: SessionListRequest,
    ) -> Result<Vec<SessionInfo>, ApiError> {
        self.session_list_inherent(ctx, req).await
    }

    async fn session_create(
        &self,
        ctx: &RequestContext,
        req: SessionCreateRequest,
    ) -> Result<SessionInfo, ApiError> {
        self.create_session(&ctx.location.directory, req.body).await
    }

    async fn session_active(
        &self,
        ctx: &RequestContext,
        req: SessionActiveRequest,
    ) -> Result<JsonObject, ApiError> {
        self.session_active_inherent(ctx, req).await
    }

    async fn session_get(
        &self,
        _ctx: &RequestContext,
        req: SessionGetRequest,
    ) -> Result<SessionInfo, ApiError> {
        let s = self.session(&req.session_id)?;
        self.session_api(&s)
    }

    async fn session_remove(
        &self,
        _ctx: &RequestContext,
        req: SessionRemoveRequest,
    ) -> Result<(), ApiError> {
        self.remove_session(&req.session_id).await
    }

    async fn session_update(
        &self,
        _ctx: &RequestContext,
        req: SessionUpdateRequest,
    ) -> Result<(), ApiError> {
        // Only title regeneration (`title: ""`) runs in the session's location.
        self.session(&req.session_id)?;
        self.update_session(&req.session_id, req.body).await
    }

    async fn session_fork(
        &self,
        ctx: &RequestContext,
        req: SessionForkRequest,
    ) -> Result<SessionInfo, ApiError> {
        self.session_fork_inherent(ctx, req).await
    }

    async fn session_switch_agent(
        &self,
        ctx: &RequestContext,
        req: SessionSwitchAgentRequest,
    ) -> Result<(), ApiError> {
        self.session_switch_agent_inherent(ctx, req).await
    }

    async fn session_switch_model(
        &self,
        ctx: &RequestContext,
        req: SessionSwitchModelRequest,
    ) -> Result<(), ApiError> {
        self.session_switch_model_inherent(ctx, req).await
    }

    async fn session_move(
        &self,
        _ctx: &RequestContext,
        req: SessionMoveRequest,
    ) -> Result<(), ApiError> {
        self.move_session(&req.session_id, req.body).await
    }

    async fn session_prompt(
        &self,
        _ctx: &RequestContext,
        req: SessionPromptRequest,
    ) -> Result<SessionInboxUser, ApiError> {
        let result = self.prompt(&req.session_id, req.body).await?;
        self.unarchive_user_session(&req.session_id)?;
        Ok(result)
    }

    async fn session_command(
        &self,
        _ctx: &RequestContext,
        req: SessionCommandRequest,
    ) -> Result<(), ApiError> {
        self.command(&req.session_id, req.body).await?;
        self.unarchive_user_session(&req.session_id)
    }

    async fn experimental_session_skill(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalSessionSkillRequest,
    ) -> Result<(), ApiError> {
        self.activate_skill(&req.session_id, &req.body.id, req.body.resume)
            .await?;
        self.unarchive_user_session(&req.session_id)
    }

    async fn session_synthetic(
        &self,
        _ctx: &RequestContext,
        req: SessionSyntheticRequest,
    ) -> Result<SessionInboxSynthetic, ApiError> {
        self.synthetic(&req.session_id, req.body).await
    }

    async fn session_shell(
        &self,
        ctx: &RequestContext,
        req: SessionShellRequest,
    ) -> Result<(), ApiError> {
        self.session_shell_inherent(ctx, req).await
    }

    async fn session_compact(
        &self,
        _ctx: &RequestContext,
        req: SessionCompactRequest,
    ) -> Result<SessionInboxCompaction, ApiError> {
        self.compact(&req.session_id, req.body).await
    }

    async fn experimental_session_wait(
        &self,
        ctx: &RequestContext,
        req: ExperimentalSessionWaitRequest,
    ) -> Result<(), ApiError> {
        self.experimental_session_wait_inherent(ctx, req).await
    }

    async fn experimental_job_list(
        &self,
        ctx: &RequestContext,
        req: ExperimentalJobListRequest,
    ) -> Result<Vec<JobInfo>, ApiError> {
        self.experimental_job_list_inherent(ctx, req).await
    }

    /// `job.cancel` (2.4.1): cancels a running job, interrupting the work it started; a finished or unknown job is
    /// left alone.
    async fn experimental_job_cancel(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalJobCancelRequest,
    ) -> Result<(), ApiError> {
        self.app.jobs.cancel_unlocated(&req.id);
        Ok(())
    }

    async fn session_revert_stage(
        &self,
        _ctx: &RequestContext,
        req: SessionRevertStageRequest,
    ) -> Result<SessionRevert, ApiError> {
        self.revert_stage(&req.session_id, &req.body.message_id, req.body.files)
            .await
    }

    async fn session_revert_clear(
        &self,
        _ctx: &RequestContext,
        req: SessionRevertClearRequest,
    ) -> Result<(), ApiError> {
        self.revert_clear(&req.session_id).await
    }

    async fn session_revert_commit(
        &self,
        _ctx: &RequestContext,
        req: SessionRevertCommitRequest,
    ) -> Result<(), ApiError> {
        self.revert_commit(&req.session_id).await
    }

    async fn session_context(
        &self,
        _ctx: &RequestContext,
        req: SessionContextRequest,
    ) -> Result<Vec<SessionMessageInfo>, ApiError> {
        self.context(&req.session_id)
    }

    async fn session_diff(
        &self,
        _ctx: &RequestContext,
        req: SessionDiffRequest,
    ) -> Result<Vec<FileDiffInfo>, ApiError> {
        self.diff(&req.session_id, req.from, req.to, req.context)
            .await
    }

    async fn session_inbox_list(
        &self,
        _ctx: &RequestContext,
        req: SessionInboxListRequest,
    ) -> Result<Vec<SessionInboxInfo>, ApiError> {
        self.inbox_list(&req.session_id)
    }

    async fn session_inbox_cancel(
        &self,
        _ctx: &RequestContext,
        req: SessionInboxCancelRequest,
    ) -> Result<(), ApiError> {
        self.inbox_cancel(&req.session_id, &req.inbox_id).await
    }

    async fn session_inbox_update(
        &self,
        _ctx: &RequestContext,
        req: SessionInboxUpdateRequest,
    ) -> Result<(), ApiError> {
        self.inbox_update(&req.session_id, &req.inbox_id, req.body.delivery)
            .await
    }

    async fn experimental_session_instructions_entry_list(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalSessionInstructionsEntryListRequest,
    ) -> Result<Vec<InstructionEntryInfo>, ApiError> {
        self.instruction_list(&req.session_id).await
    }

    async fn experimental_session_instructions_entry_put(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalSessionInstructionsEntryPutRequest,
    ) -> Result<(), ApiError> {
        let value = serde_json::to_value(&req.body.value).map_err(defect)?;
        self.instruction_put(&req.session_id, &req.key, value).await
    }

    async fn experimental_session_instructions_entry_remove(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalSessionInstructionsEntryRemoveRequest,
    ) -> Result<(), ApiError> {
        self.instruction_remove(&req.session_id, &req.key).await
    }

    async fn session_generate(
        &self,
        ctx: &RequestContext,
        req: SessionGenerateRequest,
    ) -> Result<SessionGenerateResponse, ApiError> {
        self.session_generate_inherent(ctx, req).await
    }

    async fn experimental_session_log(
        &self,
        ctx: &RequestContext,
        req: ExperimentalSessionLogRequest,
    ) -> Result<SessionLogStream, ApiError> {
        self.experimental_session_log_inherent(ctx, req).await
    }

    async fn session_interrupt(
        &self,
        ctx: &RequestContext,
        req: SessionInterruptRequest,
    ) -> Result<SessionInterruptResponse, ApiError> {
        self.session_interrupt_inherent(ctx, req).await
    }

    async fn session_background(
        &self,
        _ctx: &RequestContext,
        req: SessionBackgroundRequest,
    ) -> Result<(), ApiError> {
        self.session(&req.session_id)?;
        self.background(&req.session_id).await
    }

    async fn session_message_get(
        &self,
        _ctx: &RequestContext,
        req: SessionMessageGetRequest,
    ) -> Result<SessionMessageInfo, ApiError> {
        self.message_get(&req.session_id, &req.message_id)
    }

    async fn session_message_list(
        &self,
        _ctx: &RequestContext,
        req: SessionMessageListRequest,
    ) -> Result<Vec<SessionMessageInfo>, ApiError> {
        self.message_list(req)
    }

    async fn session_message_list_media(
        &self,
        _ctx: &RequestContext,
        req: SessionMessageListRequest,
    ) -> Result<Option<Vec<Value>>, ApiError> {
        self.message_list_media(req).await
    }

    async fn session_message_get_media(
        &self,
        _ctx: &RequestContext,
        req: SessionMessageGetRequest,
    ) -> Result<Option<Value>, ApiError> {
        self.message_get_media(&req.session_id, &req.message_id)
            .await
    }

    async fn session_inbox_list_media(
        &self,
        _ctx: &RequestContext,
        req: SessionInboxListRequest,
    ) -> Result<Option<Vec<Value>>, ApiError> {
        self.inbox_list_media(&req.session_id).await
    }

    async fn session_environment(
        &self,
        _ctx: &RequestContext,
        req: SessionEnvironmentRequest,
    ) -> Result<(), ApiError> {
        self.set_environment(&req.session_id, req.body.variables)
    }

    async fn session_view(
        &self,
        ctx: &RequestContext,
        req: SessionViewRequest,
    ) -> Result<(), ApiError> {
        self.session_view_inherent(ctx, req).await
    }

    // ---- forms -----------------------------------------------------------------------------

    async fn session_form_list(
        &self,
        ctx: &RequestContext,
        req: SessionFormListRequest,
    ) -> Result<Vec<FormInfo>, ApiError> {
        self.session_form_list_inherent(ctx, req).await
    }

    async fn session_form_create(
        &self,
        ctx: &RequestContext,
        req: SessionFormCreateRequest,
    ) -> Result<FormInfo, ApiError> {
        self.session_form_create_inherent(ctx, req).await
    }

    async fn session_form_get(
        &self,
        ctx: &RequestContext,
        req: SessionFormGetRequest,
    ) -> Result<FormDetail, ApiError> {
        self.session_form_get_inherent(ctx, req).await
    }

    async fn session_form_cancel(
        &self,
        ctx: &RequestContext,
        req: SessionFormCancelRequest,
    ) -> Result<(), ApiError> {
        self.session_form_cancel_inherent(ctx, req).await
    }

    async fn session_form_reply(
        &self,
        ctx: &RequestContext,
        req: SessionFormReplyRequest,
    ) -> Result<(), ApiError> {
        self.session_form_reply_inherent(ctx, req).await
    }

    async fn form_list(
        &self,
        ctx: &RequestContext,
        req: FormListRequest,
    ) -> Result<Vec<FormInfo>, ApiError> {
        self.form_list_inherent(ctx, req).await
    }

    // ---- model / provider / generate ----------------------------------------------------------

    async fn model_list(
        &self,
        ctx: &RequestContext,
        req: ModelListRequest,
    ) -> Result<Vec<ModelInfo>, ApiError> {
        self.model_list_inherent(ctx, req).await
    }

    async fn experimental_usage_limits(
        &self,
        ctx: &RequestContext,
        _req: ExperimentalUsageLimitsRequest,
    ) -> Result<Option<UsageLimitsInfo>, ApiError> {
        self.usage_limits(ctx).await?.map(from_json).transpose()
    }

    async fn model_default(
        &self,
        ctx: &RequestContext,
        _req: ModelDefaultRequest,
    ) -> Result<Option<ModelInfo>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let catalog = self.catalog(&loc).await?;
        catalog.default_model().map(conv).transpose()
    }

    async fn experimental_generate_text(
        &self,
        ctx: &RequestContext,
        req: ExperimentalGenerateTextRequest,
    ) -> Result<GenerateTextResponse, ApiError> {
        self.experimental_generate_text_inherent(ctx, req).await
    }

    async fn experimental_generate_image(
        &self,
        ctx: &RequestContext,
        req: ExperimentalGenerateImageRequest,
    ) -> Result<GenerateImageResponse, ApiError> {
        self.experimental_generate_image_inherent(ctx, req).await
    }

    async fn experimental_generate_decisions(
        &self,
        ctx: &RequestContext,
        req: ExperimentalGenerateDecisionsRequest,
    ) -> Result<GenerateDecisionsResponse, ApiError> {
        self.experimental_generate_decisions_inherent(ctx, req)
            .await
    }

    async fn experimental_media_get(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMediaGetRequest,
    ) -> Result<oc_server::MediaBlob, ApiError> {
        self.experimental_media_get_inherent(ctx, req).await
    }

    // ---- artifacts (`server/src/handlers/artifact.ts`, `experimental.artifacts`) ------------------

    async fn experimental_artifacts_providers(
        &self,
        ctx: &RequestContext,
        req: ExperimentalArtifactsProvidersRequest,
    ) -> Result<Vec<ArtifactProvider>, ApiError> {
        self.experimental_artifacts_providers_inherent(ctx, req)
            .await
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

    // ---- session context usage (`experimental.session.context*`, leaf-1.1.2 inherent impls) ----

    async fn experimental_session_context_usage(
        &self,
        ctx: &RequestContext,
        req: ExperimentalSessionContextUsageRequest,
    ) -> Result<SessionContextUsageInfo, ApiError> {
        self.experimental_session_context_usage_inherent(ctx, req)
            .await
    }

    async fn experimental_session_context_raw(
        &self,
        ctx: &RequestContext,
        req: ExperimentalSessionContextRawRequest,
    ) -> Result<SessionContextUsageRawInfo, ApiError> {
        self.experimental_session_context_raw_inherent(ctx, req)
            .await
    }

    // ---- automations (`automation.*`, the top-level `automations` setting) ----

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

    async fn experimental_automation_delete(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalAutomationDeleteRequest,
    ) -> Result<(), ApiError> {
        self.automation_delete(&req.automation_id).await
    }

    // ---- video generation (experimental.video_generate) and blobs ----

    async fn experimental_generate_video_create(
        &self,
        ctx: &RequestContext,
        req: ExperimentalGenerateVideoCreateRequest,
    ) -> Result<GenerateVideoCreateResponse, ApiError> {
        self.experimental_generate_video_create_inherent(ctx, req)
            .await
    }

    async fn experimental_generate_video_get(
        &self,
        ctx: &RequestContext,
        req: ExperimentalGenerateVideoGetRequest,
    ) -> Result<GenerateVideoGetResponse, ApiError> {
        self.experimental_generate_video_get_inherent(ctx, req)
            .await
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

    // ---- machines (`P6-EXP-004` / `handlers/machine.ts`; gated behind `experimental.machines` flag) ----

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

    async fn plugin_gui(
        &self,
        ctx: &RequestContext,
        req: PluginGuiRequest,
    ) -> Result<PluginGuiBundle, ApiError> {
        self.plugin_gui_inherent(ctx, req).await
    }

    /// The deprecated `POST /api/experimental/generate`: the same handler as `generate/text`.
    async fn experimental_generate_text_legacy(
        &self,
        ctx: &RequestContext,
        req: ExperimentalGenerateTextLegacyRequest,
    ) -> Result<GenerateTextResponse, ApiError> {
        let body = from_json(
            serde_json::to_value(&req.body).map_err(|e| ApiError::defect(e.to_string()))?,
        )?;
        self.experimental_generate_text(ctx, ExperimentalGenerateTextRequest { body })
            .await
    }

    async fn experimental_session_export(
        &self,
        ctx: &RequestContext,
        req: ExperimentalSessionExportRequest,
    ) -> Result<SessionTransferData, ApiError> {
        self.experimental_session_export_inherent(ctx, req).await
    }

    async fn experimental_session_import(
        &self,
        ctx: &RequestContext,
        req: ExperimentalSessionImportRequest,
    ) -> Result<SessionInfo, ApiError> {
        self.experimental_session_import_inherent(ctx, req).await
    }

    async fn provider_list(
        &self,
        ctx: &RequestContext,
        req: ProviderListRequest,
    ) -> Result<Vec<ProviderInfo>, ApiError> {
        self.provider_list_inherent(ctx, req).await
    }

    async fn provider_get(
        &self,
        ctx: &RequestContext,
        req: ProviderGetRequest,
    ) -> Result<ProviderInfo, ApiError> {
        self.provider_get_inherent(ctx, req).await
    }

    // ---- integration ----------------------------------------------------------------------------

    async fn integration_list(
        &self,
        ctx: &RequestContext,
        req: IntegrationListRequest,
    ) -> Result<Vec<IntegrationInfo>, ApiError> {
        self.integration_list_inherent(ctx, req).await
    }

    async fn integration_get(
        &self,
        ctx: &RequestContext,
        req: IntegrationGetRequest,
    ) -> Result<IntegrationInfo, ApiError> {
        let integrations = self.integrations_ready(ctx).await?;
        conv(self.integration(&integrations, &req.integration_id).await?)
    }

    async fn experimental_integration_wellknown_add(
        &self,
        ctx: &RequestContext,
        req: ExperimentalIntegrationWellknownAddRequest,
    ) -> Result<(), ApiError> {
        self.experimental_integration_wellknown_add_inherent(ctx, req)
            .await
    }

    async fn integration_connect_key(
        &self,
        ctx: &RequestContext,
        req: IntegrationConnectKeyRequest,
    ) -> Result<(), ApiError> {
        self.integration_connect_key_inherent(ctx, req).await
    }

    async fn integration_connect_external(
        &self,
        ctx: &RequestContext,
        req: IntegrationConnectExternalRequest,
    ) -> Result<(), ApiError> {
        self.integration_connect_external_inherent(ctx, req).await
    }

    async fn integration_oauth_connect(
        &self,
        ctx: &RequestContext,
        req: IntegrationOauthConnectRequest,
    ) -> Result<IntegrationAttemptEncoded, ApiError> {
        self.integration_oauth_connect_inherent(ctx, req).await
    }

    async fn integration_oauth_status(
        &self,
        ctx: &RequestContext,
        req: IntegrationOauthStatusRequest,
    ) -> Result<IntegrationAttemptStatus, ApiError> {
        self.integration_oauth_status_inherent(ctx, req).await
    }

    async fn integration_oauth_cancel(
        &self,
        ctx: &RequestContext,
        req: IntegrationOauthCancelRequest,
    ) -> Result<(), ApiError> {
        self.integration_oauth_cancel_inherent(ctx, req).await
    }

    async fn integration_oauth_complete(
        &self,
        ctx: &RequestContext,
        req: IntegrationOauthCompleteRequest,
    ) -> Result<(), ApiError> {
        self.integration_oauth_complete_inherent(ctx, req).await
    }

    async fn integration_command_connect(
        &self,
        ctx: &RequestContext,
        req: IntegrationCommandConnectRequest,
    ) -> Result<IntegrationCommandAttempt, ApiError> {
        self.integration_command_connect_inherent(ctx, req).await
    }

    async fn integration_command_status(
        &self,
        ctx: &RequestContext,
        req: IntegrationCommandStatusRequest,
    ) -> Result<IntegrationCommandAttemptStatus, ApiError> {
        self.integration_command_status_inherent(ctx, req).await
    }

    async fn integration_command_cancel(
        &self,
        ctx: &RequestContext,
        req: IntegrationCommandCancelRequest,
    ) -> Result<(), ApiError> {
        self.integration_command_cancel_inherent(ctx, req).await
    }

    // ---- mcp ----------------------------------------------------------------------------------

    async fn mcp_list(
        &self,
        ctx: &RequestContext,
        req: McpListRequest,
    ) -> Result<Vec<McpServer>, ApiError> {
        self.mcp_list_inherent(ctx, req).await
    }

    async fn mcp_resource_catalog(
        &self,
        ctx: &RequestContext,
        req: McpResourceCatalogRequest,
    ) -> Result<McpResourceCatalog, ApiError> {
        self.mcp_resource_catalog_inherent(ctx, req).await
    }

    async fn experimental_mcp_add(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMcpAddRequest,
    ) -> Result<(), ApiError> {
        self.experimental_mcp_add_inherent(ctx, req).await
    }

    async fn experimental_mcp_remove(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMcpRemoveRequest,
    ) -> Result<(), ApiError> {
        self.experimental_mcp_remove_inherent(ctx, req).await
    }

    async fn experimental_mcp_connect(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMcpConnectRequest,
    ) -> Result<(), ApiError> {
        self.experimental_mcp_connect_inherent(ctx, req).await
    }

    async fn experimental_mcp_disconnect(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMcpDisconnectRequest,
    ) -> Result<(), ApiError> {
        self.experimental_mcp_disconnect_inherent(ctx, req).await
    }

    async fn experimental_mcp_client(
        &self,
        ctx: &RequestContext,
        req: oc_server::McpClientAttachRequest,
    ) -> Result<oc_server::McpClientAttachment, ApiError> {
        self.experimental_mcp_client_inherent(ctx, req).await
    }

    // ---- credential ---------------------------------------------------------------------------

    async fn credential_list(
        &self,
        ctx: &RequestContext,
        req: CredentialListRequest,
    ) -> Result<Vec<CredentialEntry>, ApiError> {
        self.credential_list_inherent(ctx, req).await
    }

    async fn credential_create(
        &self,
        ctx: &RequestContext,
        req: CredentialCreateRequest,
    ) -> Result<CredentialEntry, ApiError> {
        self.credential_create_inherent(ctx, req).await
    }

    async fn credential_update(
        &self,
        ctx: &RequestContext,
        req: CredentialUpdateRequest,
    ) -> Result<(), ApiError> {
        self.credential_update_inherent(ctx, req).await
    }

    async fn credential_remove(
        &self,
        ctx: &RequestContext,
        req: CredentialRemoveRequest,
    ) -> Result<(), ApiError> {
        self.credential_remove_inherent(ctx, req).await
    }

    async fn credential_activate(
        &self,
        ctx: &RequestContext,
        req: CredentialActivateRequest,
    ) -> Result<(), ApiError> {
        self.credential_activate_inherent(ctx, req).await
    }

    // ---- debug --------------------------------------------------------------------------------

    async fn debug_heap_dump(
        &self,
        ctx: &RequestContext,
        req: DebugHeapDumpRequest,
    ) -> Result<DebugHeapDumpResponse, ApiError> {
        self.debug_heap_dump_inherent(ctx, req).await
    }

    // ---- project ------------------------------------------------------------------------------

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

    // ---- permission ---------------------------------------------------------------------------

    async fn permission_request_list(
        &self,
        ctx: &RequestContext,
        req: PermissionRequestListRequest,
    ) -> Result<Vec<PermissionRequest>, ApiError> {
        self.permission_request_list_inherent(ctx, req).await
    }

    async fn permission_saved_list(
        &self,
        ctx: &RequestContext,
        req: PermissionSavedListRequest,
    ) -> Result<Vec<PermissionSavedInfo>, ApiError> {
        self.permission_saved_list_inherent(ctx, req).await
    }

    async fn permission_saved_update(
        &self,
        ctx: &RequestContext,
        req: PermissionSavedUpdateRequest,
    ) -> Result<PermissionSavedInfo, ApiError> {
        self.permission_saved_update_inherent(ctx, req).await
    }

    async fn permission_saved_remove(
        &self,
        _ctx: &RequestContext,
        req: PermissionSavedRemoveRequest,
    ) -> Result<(), ApiError> {
        store::remove_saved_permission(&self.app.db, &req.id).map_err(defect)
    }

    async fn session_permission_create(
        &self,
        ctx: &RequestContext,
        req: SessionPermissionCreateRequest,
    ) -> Result<SessionPermissionCreateData, ApiError> {
        self.session_permission_create_inherent(ctx, req).await
    }

    async fn session_permission_list(
        &self,
        ctx: &RequestContext,
        req: SessionPermissionListRequest,
    ) -> Result<Vec<PermissionRequest>, ApiError> {
        self.session_permission_list_inherent(ctx, req).await
    }

    async fn session_permission_get(
        &self,
        ctx: &RequestContext,
        req: SessionPermissionGetRequest,
    ) -> Result<PermissionRequest, ApiError> {
        self.session_permission_get_inherent(ctx, req).await
    }

    async fn session_permission_reply(
        &self,
        ctx: &RequestContext,
        req: SessionPermissionReplyRequest,
    ) -> Result<(), ApiError> {
        self.session_permission_reply_inherent(ctx, req).await
    }

    // ---- filesystem ---------------------------------------------------------------------------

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

    // ---- command / skill / reference ----------------------------------------------------------

    async fn command_list(
        &self,
        ctx: &RequestContext,
        req: CommandListRequest,
    ) -> Result<Vec<CommandInfo>, ApiError> {
        self.command_list_inherent(ctx, req).await
    }

    async fn skill_list(
        &self,
        ctx: &RequestContext,
        req: SkillListRequest,
    ) -> Result<Vec<SkillInfo>, ApiError> {
        self.skill_list_inherent(ctx, req).await
    }

    async fn reference_list(
        &self,
        ctx: &RequestContext,
        req: ReferenceListRequest,
    ) -> Result<Vec<ReferenceInfo>, ApiError> {
        self.reference_list_inherent(ctx, req).await
    }

    // ---- rpc ----------------------------------------------------------------------------------

    async fn rpc_call(
        &self,
        ctx: &RequestContext,
        req: RpcCallRequest,
    ) -> Result<RpcOutput, ApiError> {
        self.rpc_call_inherent(ctx, req).await
    }

    // ---- events -------------------------------------------------------------------------------

    async fn event_subscribe(
        &self,
        ctx: &RequestContext,
        req: EventSubscribeRequest,
    ) -> Result<EventSubscription, ApiError> {
        self.event_subscribe_inherent(ctx, req).await
    }

    // ---- pty / shell / persistent pty (TODO(core)) --------------------------------------------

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

    async fn server_info(
        &self,
        ctx: &RequestContext,
        _req: ServerInfoRequest,
    ) -> Result<ServerInfo, ApiError> {
        let available = self.persistent().await.available();
        Ok(ctx.server.info(Some(available)))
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

    // ---- worktree -----------------------------------------------------------------------------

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

    async fn experimental_session_stats(
        &self,
        ctx: &RequestContext,
        req: ExperimentalSessionStatsRequest,
    ) -> Result<SessionStatsInfo, ApiError> {
        self.experimental_session_stats_inherent(ctx, req).await
    }

    async fn worktree_list(
        &self,
        ctx: &RequestContext,
        req: WorktreeListRequest,
    ) -> Result<WorktreeList, ApiError> {
        self.worktree_list_inherent(ctx, req).await
    }

    // ---- vcs ----------------------------------------------------------------------------------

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

    // ---- debug / migration --------------------------------------------------------------------

    async fn debug_location_list(
        &self,
        ctx: &RequestContext,
        req: DebugLocationListRequest,
    ) -> Result<Vec<LocationPublicRef>, ApiError> {
        self.debug_location_list_inherent(ctx, req).await
    }

    async fn debug_location_evict(
        &self,
        ctx: &RequestContext,
        _req: DebugLocationEvictRequest,
    ) -> Result<(), ApiError> {
        self.locations.evict(&ctx.location.directory).await;
        Ok(())
    }

    async fn experimental_migration_v1_status(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMigrationV1StatusRequest,
    ) -> Result<ExperimentalMigrationV1StatusResponse, ApiError> {
        self.experimental_migration_v1_status_inherent(ctx, req)
            .await
    }

    // ---- websearch (TODO(core)) ---------------------------------------------------------------

    async fn websearch_providers(
        &self,
        ctx: &RequestContext,
        _req: WebsearchProvidersRequest,
    ) -> Result<Vec<WebSearchProvider>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let websearch = self.configure_websearch(&loc);
        websearch.providers().await.into_iter().map(conv).collect()
    }

    async fn websearch_query(
        &self,
        ctx: &RequestContext,
        req: WebsearchQueryRequest,
    ) -> Result<WebSearchResponseEncoded, ApiError> {
        self.websearch_query_inherent(ctx, req).await
    }

    // ---- config -------------------------------------------------------------------------------

    async fn config_get(
        &self,
        ctx: &RequestContext,
        _req: ConfigGetRequest,
    ) -> Result<Vec<ConfigEntry>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        loc.location.entries.iter().map(conv).collect()
    }

    async fn experimental_flag_get(
        &self,
        ctx: &RequestContext,
        req: ExperimentalFlagGetRequest,
    ) -> Result<indexmap::IndexMap<String, bool>, ApiError> {
        self.experimental_flag_get_inherent(ctx, req).await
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

    async fn config_shells(
        &self,
        ctx: &RequestContext,
        req: ConfigShellsRequest,
    ) -> Result<Vec<ConfigShellOption>, ApiError> {
        self.config_shells_inherent(ctx, req).await
    }

    async fn experimental_config_update(
        &self,
        ctx: &RequestContext,
        req: ExperimentalConfigUpdateRequest,
    ) -> Result<(), ApiError> {
        self.experimental_config_update_inherent(ctx, req).await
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

    async fn experimental_voice_models(
        &self,
        ctx: &RequestContext,
        _req: ExperimentalVoiceModelsRequest,
    ) -> Result<VoiceModelsResponse, ApiError> {
        crate::voice::models(self, ctx).await
    }

    async fn experimental_voice_session(
        &self,
        ctx: &RequestContext,
        req: ExperimentalVoiceSessionRequest,
    ) -> Result<VoiceSessionResponse, ApiError> {
        crate::voice::session(self, ctx, req.body).await
    }

    async fn experimental_machine_update(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMachineUpdateRequest,
    ) -> Result<MachineUpdateResult, ApiError> {
        self.experimental_machine_update_inherent(ctx, req).await
    }

    // ---- experimental.machine.file -----------------------------------------------------------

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
}
