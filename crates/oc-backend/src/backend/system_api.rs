//! `oc_server::SystemBackend` for [`Engine`]: the server, config, model, provider, permission and the remaining operations,
//! as thin adapters over the `*_inherent` methods in the sibling modules.

use async_trait::async_trait;
use oc_server::generated::*;
use oc_server::{
    ApiError, EventSubscribeRequest, EventSubscription, RequestContext, SystemBackend,
};

use crate::engine::Engine;
use crate::store;
use crate::util::{conv, defect, from_json};

#[async_trait]
impl SystemBackend for Engine {
    fn set_code_mode_api(&self, api: std::sync::Weak<oc_tools::host::CodeModeApiHandler>) {
        self.app.set_code_mode_api(api);
    }

    async fn remote_access_denied(&self) -> Result<Option<String>, ApiError> {
        self.remote_access_denied_inherent().await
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

    async fn experimental_generate_speech(
        &self,
        ctx: &RequestContext,
        req: ExperimentalGenerateSpeechRequest,
    ) -> Result<bytes::Bytes, ApiError> {
        self.experimental_generate_speech_inherent(ctx, req).await
    }

    async fn experimental_generate_transcription(
        &self,
        ctx: &RequestContext,
        req: ExperimentalGenerateTranscriptionRequest,
    ) -> Result<GenerateTranscriptionResponse, ApiError> {
        self.experimental_generate_transcription_inherent(ctx, req)
            .await
    }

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

    async fn debug_heap_dump(
        &self,
        ctx: &RequestContext,
        req: DebugHeapDumpRequest,
    ) -> Result<DebugHeapDumpResponse, ApiError> {
        self.debug_heap_dump_inherent(ctx, req).await
    }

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

    async fn rpc_call(
        &self,
        ctx: &RequestContext,
        req: RpcCallRequest,
    ) -> Result<RpcOutput, ApiError> {
        self.rpc_call_inherent(ctx, req).await
    }

    async fn event_subscribe(
        &self,
        ctx: &RequestContext,
        req: EventSubscribeRequest,
    ) -> Result<EventSubscription, ApiError> {
        self.event_subscribe_inherent(ctx, req).await
    }

    async fn server_info(
        &self,
        ctx: &RequestContext,
        _req: ServerInfoRequest,
    ) -> Result<ServerInfo, ApiError> {
        let available = self.persistent().await.available();
        Ok(ctx.server.info(Some(available)))
    }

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
}
