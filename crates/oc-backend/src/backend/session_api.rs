//! `oc_server::SessionBackend` for [`Engine`]: the session operations,
//! as thin adapters over the `*_inherent` methods in the sibling modules.

use async_trait::async_trait;
use oc_server::generated::*;
use oc_server::{
    ApiError, RequestContext, SessionBackend, SessionListRequest, SessionLogStream,
    SessionMessageListRequest,
};
use serde_json::Value;

use crate::engine::Engine;
use crate::util::defect;

#[async_trait]
impl SessionBackend for Engine {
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

    async fn experimental_session_stats(
        &self,
        ctx: &RequestContext,
        req: ExperimentalSessionStatsRequest,
    ) -> Result<SessionStatsInfo, ApiError> {
        self.experimental_session_stats_inherent(ctx, req).await
    }

    async fn experimental_session_asset(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalSessionAssetRequest,
    ) -> Result<SessionAssetListResponse, ApiError> {
        use oc_core::session::asset::{
            self, AssetError, AssetOrder, AssetSource, AssetType, ListQuery,
        };

        if !self.session_asset_enabled().await {
            return Err(ApiError::service_unavailable(
                "Session assets are off. Turn on the session_asset flag.",
                Some("session_asset".to_string()),
            ));
        }

        let session = self.session(&req.session_id)?;
        let limit = asset::parse_limit(req.limit.as_deref())
            .map_err(|e| ApiError::invalid_request(e.to_string()))?;
        let cursor = match req.cursor.as_deref() {
            Some(c) => {
                Some(asset::parse_cursor(c).map_err(|e| ApiError::invalid_request(e.to_string()))?)
            }
            None => None,
        };
        let types = req.r#type.map(|ts| {
            ts.into_iter()
                .map(|t| match t {
                    SessionAssetType::Image => AssetType::Image,
                    SessionAssetType::Video => AssetType::Video,
                    SessionAssetType::Audio => AssetType::Audio,
                    SessionAssetType::Document => AssetType::Document,
                })
                .collect()
        });
        let order = match req.order.unwrap_or(SessionAssetOrder::Asc) {
            SessionAssetOrder::Asc => AssetOrder::Asc,
            SessionAssetOrder::Desc => AssetOrder::Desc,
        };
        let source = req.source.map(|s| match s {
            SessionAssetSource::User => AssetSource::User,
            SessionAssetSource::Tool => AssetSource::Tool,
            SessionAssetSource::Generated => AssetSource::Generated,
            SessionAssetSource::Reply => AssetSource::Reply,
            SessionAssetSource::Written => AssetSource::Written,
        });

        let query = ListQuery {
            types,
            order,
            counts: req.counts.unwrap_or(false),
            source,
            message_id: req.message_id,
            distinct: req.distinct.unwrap_or(false),
            limit,
            cursor,
        };

        let result =
            asset::list_session_assets(&self.app.db, &session, &query).map_err(|e| match e {
                AssetError::InvalidCursor(m) | AssetError::InvalidLimit(m) => {
                    ApiError::invalid_request(m)
                }
                AssetError::Other(err) => defect(err),
            })?;

        let data = result
            .data
            .into_iter()
            .map(|r| SessionAssetInfo {
                id: r.id,
                session_id: r.session_id,
                message_id: r.message_id,
                call_id: r.call_id,
                source: match r.source {
                    AssetSource::User => SessionAssetSource::User,
                    AssetSource::Tool => SessionAssetSource::Tool,
                    AssetSource::Generated => SessionAssetSource::Generated,
                    AssetSource::Reply => SessionAssetSource::Reply,
                    AssetSource::Written => SessionAssetSource::Written,
                },
                r#type: match r.kind {
                    AssetType::Image => SessionAssetType::Image,
                    AssetType::Video => SessionAssetType::Video,
                    AssetType::Audio => SessionAssetType::Audio,
                    AssetType::Document => SessionAssetType::Document,
                },
                mime: r.mime,
                name: r.name,
                key: r.key,
                blob_id: r.blob_id.map(Value::String),
                path: r.path,
                environment_id: r.environment_id,
                bytes: r.bytes.map(|b| b as f64),
                size: r.size.map(|s| BlobSize {
                    width: s.width,
                    height: s.height,
                }),
                duration_ms: r.duration_ms.map(|d| d as f64),
                text: r.text,
                time: SessionAssetTime {
                    created: r.created as f64,
                    updated: r.updated as f64,
                },
            })
            .collect();

        let counts = result.counts.map(|c| SessionAssetCounts {
            image: c.image as f64,
            video: c.video as f64,
            audio: c.audio as f64,
            document: c.document as f64,
        });

        Ok(SessionAssetListResponse {
            data,
            cursor: SessionAssetListResponseCursor {
                next: result.next_cursor,
            },
            counts,
        })
    }
}
