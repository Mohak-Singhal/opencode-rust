//! `impl oc_server::Backend for Engine` — one method per operationId.

use std::sync::Arc;

use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use oc_server::generated::*;
use oc_server::{
    ApiError, Backend, EventSubscribeRequest, EventSubscription, FsFile, FsReadRequest,
    RequestContext, SessionListRequest, SessionLogStream, SessionMessageListRequest,
    SkillFileRequest,
};
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::engine::Engine;
use crate::sessions::{active_map, session_error};
use crate::store;
use crate::util::{conv, defect, defect_chain, from_json};
use oc_core::form::FormError;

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

    // ---- location / agent ---------------------------------------------------------------------

    async fn experimental_skill_file(
        &self,
        ctx: &RequestContext,
        req: SkillFileRequest,
    ) -> Result<bytes::Bytes, ApiError> {
        use std::path::{Component, Path};
        if req.path.is_empty()
            || Path::new(&req.path)
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
        {
            return Err(ApiError::file_not_found(req.path));
        }
        let loc = self.locations.get(&ctx.location.directory).await?;
        let skills = self.skills(&loc).await;
        let Some(skill) = skills.iter().find(|skill| skill.id == req.skill_id) else {
            return Err(ApiError::skill_not_found(req.skill_id));
        };
        if req.path == "SKILL.md" {
            return Ok(bytes::Bytes::from(skill.content.clone()));
        }
        if let Some((_, contents)) = skill.files.iter().find(|(path, _)| path == &req.path) {
            return Ok(bytes::Bytes::from(contents.clone()));
        }
        let root = skill
            .path
            .parent()
            .ok_or_else(|| ApiError::file_not_found(req.path.clone()))?;
        let candidate = tokio::fs::canonicalize(root.join(&req.path))
            .await
            .map_err(|_| ApiError::file_not_found(req.path.clone()))?;
        let root = tokio::fs::canonicalize(root)
            .await
            .map_err(|_| ApiError::file_not_found(req.path.clone()))?;
        if !candidate.starts_with(root) {
            return Err(ApiError::file_not_found(req.path));
        }
        let metadata = tokio::fs::metadata(&candidate)
            .await
            .map_err(|_| ApiError::file_not_found(req.path.clone()))?;
        if !metadata.is_file() {
            return Err(ApiError::file_not_found(req.path));
        }
        tokio::fs::read(candidate)
            .await
            .map(bytes::Bytes::from)
            .map_err(|_| ApiError::file_not_found(req.path))
    }

    async fn location_get(
        &self,
        ctx: &RequestContext,
        _req: LocationGetRequest,
    ) -> Result<LocationPublicInfo, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        Ok(LocationPublicInfo {
            directory: loc.key.clone(),
            project: LocationPublicInfoProject {
                id: loc.project_id().to_string(),
                directory: loc.project_directory().display().to_string(),
                canonical: loc.location.project.canonical.display().to_string(),
            },
        })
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
        _req: AgentListRequest,
    ) -> Result<Vec<AgentInfo>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        // 2.2.7 (#62796): the agents loaded so far; plugin agents announce themselves with `agent.updated`.
        self.agents(&loc)
            .await
            .list()
            .into_iter()
            .map(crate::util::agent_info)
            .collect()
    }

    async fn agent_get(
        &self,
        ctx: &RequestContext,
        req: AgentGetRequest,
    ) -> Result<AgentInfo, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        match self.agents(&loc).await.items.get(&req.agent_id) {
            Some(a) => crate::util::agent_info(a),
            None => Err(ApiError::agent_not_found(req.agent_id)),
        }
    }

    // ---- plugin -------------------------------------------------------------------------------

    async fn plugin_list(
        &self,
        ctx: &RequestContext,
        _req: PluginListRequest,
    ) -> Result<Vec<PluginInfo>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        self.app
            .plugins
            .inventory(&loc.key)
            .into_iter()
            .map(from_json)
            .collect()
    }

    async fn plugin_check(
        &self,
        ctx: &RequestContext,
        req: PluginCheckRequest,
    ) -> Result<Vec<PluginInfo>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let inventory = self.app.plugins.inventory(&loc.key);
        let targets = package_targets(&inventory);
        if let Some(t) = req.body.target.as_ref().filter(|t| !targets.contains(t)) {
            return Err(ApiError::invalid_request(format!(
                "Plugin package is not in the current server inventory: {t}"
            ))
            .with_field("target"));
        }
        let selected: Vec<String> = targets
            .into_iter()
            .filter(|t| req.body.target.as_ref().is_none_or(|s| s == t))
            .collect();
        let mut outdated = std::collections::HashMap::new();
        for target in &selected {
            outdated.insert(target.clone(), self.plugin_outdated(target).await);
        }
        inventory
            .into_iter()
            .map(|mut plugin| {
                let target = plugin
                    .pointer("/source/target")
                    .and_then(Value::as_str)
                    .map(String::from);
                if plugin.pointer("/source/type").and_then(Value::as_str) == Some("package")
                    && let Some(target) = target
                    && let Some(flag) = outdated.get(&target)
                {
                    let source = plugin["source"].clone();
                    let mut next = json!({ "type": "package", "target": target });
                    if let Some(v) = source.get("version") {
                        next["version"] = v.clone();
                    }
                    if *flag {
                        next["outdated"] = json!(true);
                    }
                    if source.get("updating").and_then(Value::as_bool) == Some(true) {
                        next["updating"] = json!(true);
                    }
                    plugin["source"] = next;
                }
                from_json(plugin)
            })
            .collect()
    }

    async fn plugin_update(
        &self,
        ctx: &RequestContext,
        req: PluginUpdateRequest,
    ) -> Result<(), ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let targets = package_targets(&self.app.plugins.inventory(&loc.key));
        let unknown: Vec<String> = req
            .body
            .targets
            .iter()
            .filter(|t| !targets.contains(t))
            .cloned()
            .collect();
        if !unknown.is_empty() {
            return Err(ApiError::invalid_request(format!(
                "Plugin packages are not in the current server inventory: {}",
                unknown.join(", ")
            ))
            .with_field("targets"));
        }
        let mut failures = vec![];
        for target in &req.body.targets {
            if let Err(e) = self.plugin_install_update(target).await {
                failures.push(format!("{target}: {e}"));
            }
        }
        if !req.body.targets.is_empty() {
            self.app.plugins.load(loc.location.clone(), true).await;
        }
        if !failures.is_empty() {
            return Err(ApiError::service_unavailable(
                format!("Failed to update plugin packages: {}", failures.join("; ")),
                Some("plugin".into()),
            ));
        }
        Ok(())
    }

    // ---- session -----------------------------------------------------------------------------

    async fn session_list(
        &self,
        _ctx: &RequestContext,
        req: SessionListRequest,
    ) -> Result<Vec<SessionInfo>, ApiError> {
        let db = self.app.db.clone();
        let rows = crate::fs::blocking_read(move || {
            store::list_sessions(&db, &req.query, Some(req.limit)).map_err(defect)
        })
        .await?;
        rows.iter().map(|s| self.session_api(s)).collect()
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
        _ctx: &RequestContext,
        _req: SessionActiveRequest,
    ) -> Result<JsonObject, ApiError> {
        let ids = self
            .app
            .coordinator
            .get()
            .map(|c| c.active())
            .unwrap_or_default();
        conv(active_map(ids))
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
        _ctx: &RequestContext,
        req: SessionForkRequest,
    ) -> Result<SessionInfo, ApiError> {
        let parent = self.session(&req.session_id)?;
        // `mediaBlob(parent)`: the parent's location decides whether the copy's media is stored as blobs, so it
        // is booted when nothing loaded it yet (one that cannot boot keeps media inline).
        if !self.app.bus.media_blob_known(&parent.location.directory) {
            let _ = self.locations.get(&parent.location.directory).await;
        }
        let forked = self.fork_session(&req.session_id, req.body.before)?;
        self.fork_hook(&forked.id).await;
        Ok(forked)
    }

    async fn session_switch_agent(
        &self,
        _ctx: &RequestContext,
        req: SessionSwitchAgentRequest,
    ) -> Result<(), ApiError> {
        self.session(&req.session_id)?;
        // `session.switchAgent` and `session.switchModel` run outside any location since 2.2.
        oc_core::bus::without_location(|| {
            self.app
                .sessions
                .switch_agent(&req.session_id, &req.body.agent)
        })
        .map_err(session_error)
    }

    async fn session_switch_model(
        &self,
        _ctx: &RequestContext,
        req: SessionSwitchModelRequest,
    ) -> Result<(), ApiError> {
        self.session(&req.session_id)?;
        let model = conv(req.body.model)?;
        oc_core::bus::without_location(|| self.app.sessions.switch_model(&req.session_id, model))
            .map_err(session_error)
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
        _ctx: &RequestContext,
        req: SessionShellRequest,
    ) -> Result<(), ApiError> {
        self.session_scope(&req.session_id).await?;
        self.unarchive_user_session(&req.session_id)?;
        let Some(runner) = &self.runner else {
            return Err(ApiError::defect(
                "session shell requires the session runner",
            ));
        };
        runner
            .session_shell(&req.session_id, req.body.id, &req.body.command)
            .await
            .map_err(|e| match self.session(&req.session_id) {
                Err(nf) => nf,
                Ok(_) => defect_chain(e),
            })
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
        _ctx: &RequestContext,
        req: ExperimentalSessionWaitRequest,
    ) -> Result<(), ApiError> {
        self.session(&req.session_id)?;
        if let Some(c) = self.app.coordinator.get() {
            c.await_idle(&req.session_id).await;
        }
        Ok(())
    }

    /// `GET /api/experimental/job` (handlers/job.ts): an unknown session is a 404 before anything is listed.
    async fn experimental_job_list(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalJobListRequest,
    ) -> Result<Vec<JobInfo>, ApiError> {
        if let Some(session) = &req.session_id {
            self.session(session)?;
        }
        let filter = oc_core::job::ListFilter {
            session_id: req.session_id,
            kind: req.kind.map(|kind| kind.as_str().to_string()),
            status: req
                .status
                .map(|status| oc_core::job::parse_status(status.as_str())),
            descendants: req.descendants == Some(true),
        };
        let db = &self.app.db;
        let parent = |id: &str| db.session_get(id).ok().flatten().and_then(|s| s.parent_id);
        let jobs = oc_core::job::list_background(self.app.jobs.background_jobs(), &filter, parent);
        Ok(jobs.into_iter().map(crate::util::job_info).collect())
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
        _ctx: &RequestContext,
        req: SessionGenerateRequest,
    ) -> Result<SessionGenerateResponse, ApiError> {
        self.session_scope(&req.session_id).await?;
        let Some(runner) = &self.runner else {
            return Err(ApiError::service_unavailable(
                "Session generation is not available",
                Some("session generation".into()),
            ));
        };
        match runner
            .session_generate(&req.session_id, &req.body.prompt)
            .await
        {
            Ok(generated) => Ok(SessionGenerateResponse {
                data: SessionGenerateResponseData {
                    text: generated.text,
                    tokens: TokenUsageInfo {
                        input: generated.tokens.input as f64,
                        output: generated.tokens.output as f64,
                        reasoning: generated.tokens.reasoning as f64,
                        cache: TokenUsageInfoCache {
                            read: generated.tokens.cache.read as f64,
                            write: generated.tokens.cache.write as f64,
                        },
                    },
                    cost: generated.cost,
                },
            }),
            Err(e) => match self.session(&req.session_id) {
                Err(nf) => Err(nf),
                Ok(_) => Err(ApiError::service_unavailable(
                    e.to_string(),
                    Some("session generation".into()),
                )),
            },
        }
    }

    async fn experimental_session_log(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalSessionLogRequest,
    ) -> Result<SessionLogStream, ApiError> {
        self.session(&req.session_id)?;
        let id = req.session_id.clone();
        let db = self.app.db.clone();
        // Subscribe before the historical read so commits during replay are not missed.
        let rx = req
            .follow
            .unwrap_or(false)
            .then(|| self.app.bus.subscribe());
        let mut sequence = req.after.unwrap_or(-1);
        let target = store::latest_seq(&db, &id).map_err(defect)?;
        let mut replay: Vec<Value> = Vec::new();
        loop {
            let page = store::read_events(&db, &id, sequence, target).map_err(defect)?;
            let Some(last) = page.last().map(|p| p.0) else {
                break;
            };
            sequence = last;
            replay.extend(page.into_iter().map(|p| p.1));
            if last >= target {
                break;
            }
        }
        let mut marker = json!({"type": "log.synced", "aggregateID": id});
        if target >= 0 {
            marker["seq"] = json!(target);
        }
        replay.push(marker);
        let head = futures::stream::iter(replay.into_iter().map(Ok));
        let Some(rx) = rx else {
            return Ok(head.boxed());
        };
        let live = futures::stream::unfold(
            (rx, sequence, db, id),
            |(mut rx, mut seq, db, id)| async move {
                loop {
                    match rx.recv().await {
                        Ok(env) if env.durable.as_ref().is_some_and(|d| d.aggregate_id == id) => {
                            let target = store::latest_seq(&db, &id).unwrap_or(seq);
                            if target <= seq {
                                continue;
                            }
                            let mut items = Vec::new();
                            while let Ok(page) = store::read_events(&db, &id, seq, target) {
                                let Some(last) = page.last().map(|p| p.0) else {
                                    break;
                                };
                                seq = last;
                                items.extend(page.into_iter().map(|p| Ok(p.1)));
                                if last >= target {
                                    break;
                                }
                            }
                            if items.is_empty() {
                                continue;
                            }
                            return Some((futures::stream::iter(items), (rx, seq, db, id)));
                        }
                        Ok(_) | Err(RecvError::Lagged(_)) => continue,
                        Err(RecvError::Closed) => return None,
                    }
                }
            },
        )
        .flatten();
        Ok(head.chain(live).boxed())
    }

    async fn session_interrupt(
        &self,
        _ctx: &RequestContext,
        req: SessionInterruptRequest,
    ) -> Result<SessionInterruptResponse, ApiError> {
        let interrupted = self
            .interrupt(&req.session_id, req.resume.unwrap_or(false))
            .await?;
        Ok(SessionInterruptResponse { interrupted })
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
        _ctx: &RequestContext,
        req: SessionViewRequest,
    ) -> Result<(), ApiError> {
        self.app
            .sessions
            .view(&req.session_id, req.body.idle as u64)
            .map_err(session_error)
    }

    // ---- forms -----------------------------------------------------------------------------

    async fn session_form_list(
        &self,
        ctx: &RequestContext,
        req: SessionFormListRequest,
    ) -> Result<Vec<FormInfo>, ApiError> {
        if req.session_id != "global" {
            // `form-location.ts`: a session whose location is not live has no forms, and is not booted to find out.
            let session = self.session(&req.session_id)?;
            if !self.locations.is_live(&session.location.directory) {
                return Ok(vec![]);
            }
        }
        self.form_scope(ctx, &req.session_id).await?;
        self.app
            .forms
            .list(Some(&req.session_id))
            .into_iter()
            .map(from_json)
            .collect()
    }

    async fn session_form_create(
        &self,
        ctx: &RequestContext,
        req: SessionFormCreateRequest,
    ) -> Result<FormInfo, ApiError> {
        self.form_scope(ctx, &req.session_id).await?;
        let mut input = serde_json::to_value(&req.body).map_err(defect)?;
        input["sessionID"] = json!(req.session_id);
        match self.app.forms.create(&input) {
            Ok(form) => from_json(form),
            Err(FormError::AlreadyExists(id)) => Err(ApiError::conflict(
                format!("Form already exists: {id}"),
                Some(id),
            )),
            Err(FormError::InvalidForm(m)) => {
                Err(ApiError::invalid_request(m).with_field("fields"))
            }
            Err(e) => Err(form_error(e)),
        }
    }

    async fn session_form_get(
        &self,
        ctx: &RequestContext,
        req: SessionFormGetRequest,
    ) -> Result<FormDetail, ApiError> {
        self.form_scope(ctx, &req.session_id).await?;
        let mut form = self.owned_form(&req.session_id, &req.form_id)?;
        let state = self
            .app
            .forms
            .state(&req.form_id)
            .map_err(|_| ApiError::form_not_found(&req.form_id))?;
        form["state"] = state.to_json();
        from_json(form)
    }

    async fn session_form_cancel(
        &self,
        ctx: &RequestContext,
        req: SessionFormCancelRequest,
    ) -> Result<(), ApiError> {
        self.form_scope(ctx, &req.session_id).await?;
        self.owned_form(&req.session_id, &req.form_id)?;
        self.app
            .forms
            .cancel(&req.form_id, req.message)
            .map_err(form_error)
    }

    async fn session_form_reply(
        &self,
        ctx: &RequestContext,
        req: SessionFormReplyRequest,
    ) -> Result<(), ApiError> {
        self.form_scope(ctx, &req.session_id).await?;
        self.owned_form(&req.session_id, &req.form_id)?;
        let answer = serde_json::to_value(&req.body.answer).map_err(defect)?;
        let answer = answer.as_object().cloned().unwrap_or_default();
        self.app
            .forms
            .reply(&req.form_id, answer)
            .map_err(form_error)
    }

    async fn form_list(
        &self,
        ctx: &RequestContext,
        _req: FormListRequest,
    ) -> Result<Vec<FormInfo>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        // Form services are per location upstream: keep forms of sessions located here (and the
        // `global` MCP-elicitation forms).
        let here = self.locations.canonical_of(&loc.key);
        self.app
            .forms
            .list(None)
            .into_iter()
            .filter(|f| {
                let sid = f
                    .get("sessionID")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                sid == "global"
                    || self
                        .app
                        .db
                        .session_get(sid)
                        .ok()
                        .flatten()
                        .is_some_and(|s| self.locations.canonical_of(&s.location.directory) == here)
            })
            .map(from_json)
            .collect()
    }

    // ---- model / provider / generate ----------------------------------------------------------

    async fn model_list(
        &self,
        ctx: &RequestContext,
        req: ModelListRequest,
    ) -> Result<Vec<ModelInfo>, ApiError> {
        // `?types=`: any string (`Model.Type` is open-ended), in request order.
        let types: Vec<String> = req
            .types
            .unwrap_or_default()
            .into_iter()
            .filter_map(|t| serde_json::to_value(t).ok()?.as_str().map(String::from))
            .collect();
        self.model_list_of(ctx, &types).await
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
        _ctx: &RequestContext,
        req: ExperimentalGenerateTextRequest,
    ) -> Result<GenerateTextResponse, ApiError> {
        // Runs at the location whose directory is the global config directory, with what its plugins loaded so far.
        let directory = self.app.global.config.display().to_string();
        self.locations.get(&directory).await?;
        let Some(runner) = &self.runner else {
            return Err(unavailable("generate"));
        };
        let model = req.body.model.map(crate::util::core_model_ref);
        match runner
            .generate_text(&directory, &req.body.prompt, model)
            .await
        {
            Ok(text) => from_json(json!({"data": {"text": text}})),
            Err(e) => Err(generate_error(e)),
        }
    }

    async fn experimental_generate_image(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalGenerateImageRequest,
    ) -> Result<GenerateImageResponse, ApiError> {
        let directory = self.app.global.config.display().to_string();
        self.locations.get(&directory).await?;
        let Some(runner) = &self.runner else {
            return Err(unavailable("generate"));
        };
        let body = serde_json::to_value(&req.body).map_err(|e| defect(e.to_string()))?;
        match runner.generate_image(&directory, &body).await {
            Ok(data) => from_json(json!({ "data": data })),
            Err(e) => Err(generate_error(e)),
        }
    }

    async fn experimental_generate_decisions(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalGenerateDecisionsRequest,
    ) -> Result<GenerateDecisionsResponse, ApiError> {
        let directory = self.app.global.config.display().to_string();
        self.locations.get(&directory).await?;
        let questions =
            serde_json::to_value(&req.body.questions).map_err(|e| defect(e.to_string()))?;
        let names: Vec<&str> = questions
            .as_array()
            .map(|q| {
                q.iter()
                    .filter_map(|q| q.get("name").and_then(Value::as_str))
                    .collect()
            })
            .unwrap_or_default();
        let unique: std::collections::HashSet<&str> = names.iter().copied().collect();
        if unique.len() != names.len() {
            return Err(
                ApiError::invalid_request("Decision question names must be unique")
                    .with_field("questions"),
            );
        }
        let Some(runner) = &self.runner else {
            return Err(unavailable("generate"));
        };
        let body = serde_json::to_value(&req.body).map_err(|e| defect(e.to_string()))?;
        match runner.generate_decisions(&directory, &body).await {
            Ok(data) => from_json(json!({ "data": data })),
            Err(e) => Err(generate_error(e)),
        }
    }

    async fn experimental_media_get(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalMediaGetRequest,
    ) -> Result<oc_server::MediaBlob, ApiError> {
        let blob = self
            .app
            .db
            .with(|c| oc_storage::stored::read_blob(c, &req.hash))
            .map_err(defect)?;
        match blob {
            Some((mime, data)) => Ok(oc_server::MediaBlob {
                mime,
                data: data.into(),
            }),
            None => Err(ApiError::file_not_found_message(
                format!("/api/experimental/media/{}", req.hash),
                format!("Media blob not found: {}", req.hash),
            )),
        }
    }

    // ---- artifacts (`server/src/handlers/artifact.ts`, `experimental.artifacts`) ------------------

    async fn experimental_artifacts_providers(
        &self,
        ctx: &RequestContext,
        _req: ExperimentalArtifactsProvidersRequest,
    ) -> Result<Vec<ArtifactProvider>, ApiError> {
        let loc = self.artifact_location(ctx, None, None).await?;
        let list = oc_core::artifact::Service::new(&self.app, &loc.location)
            .providers()
            .await
            .map_err(artifact_error)?;
        list.into_iter().map(from_json).collect()
    }

    async fn experimental_artifacts_list(
        &self,
        ctx: &RequestContext,
        req: ExperimentalArtifactsListRequest,
    ) -> Result<Vec<ArtifactInfo>, ApiError> {
        let loc = self
            .artifact_location(ctx, req.session_id.as_deref(), None)
            .await?;
        let provider = req
            .provider
            .as_deref()
            .map(|p| oc_tools::util::js::trim(p).to_string());
        let list = oc_core::artifact::Service::new(&self.app, &loc.location)
            .list(req.session_id.as_deref(), provider.as_deref())
            .map_err(artifact_error)?;
        list.iter().map(conv).collect()
    }

    async fn experimental_artifacts_create(
        &self,
        ctx: &RequestContext,
        req: ExperimentalArtifactsCreateRequest,
    ) -> Result<ArtifactInfo, ApiError> {
        let loc = self
            .artifact_location(ctx, req.body.session_id.as_deref(), None)
            .await?;
        let body = req.body;
        let input = oc_core::artifact::CreateInput {
            title: body.title,
            files: oc_core::artifact::js_entries(body.files)
                .into_iter()
                .map(|(k, v)| (k, v.into_bytes()))
                .collect(),
            entry: body.entry,
            provider: body
                .provider
                .map(|p| oc_tools::util::js::trim(&p).to_string()),
            visibility: body.visibility.map(|v| v.as_str().to_string()),
            session_id: body.session_id,
        };
        let info = oc_core::artifact::Service::new(&self.app, &loc.location)
            .create(input)
            .await
            .map_err(artifact_error)?;
        conv(&info)
    }

    async fn experimental_artifacts_get(
        &self,
        ctx: &RequestContext,
        req: ExperimentalArtifactsGetRequest,
    ) -> Result<ArtifactContent, ApiError> {
        let loc = self
            .artifact_location(ctx, None, Some(&req.artifact_id))
            .await?;
        let content = oc_core::artifact::Service::new(&self.app, &loc.location)
            .get(&req.artifact_id)
            .await
            .map_err(artifact_error)?;
        from_json(content)
    }

    async fn experimental_artifacts_update(
        &self,
        ctx: &RequestContext,
        req: ExperimentalArtifactsUpdateRequest,
    ) -> Result<ArtifactInfo, ApiError> {
        let loc = self
            .artifact_location(ctx, req.body.session_id.as_deref(), Some(&req.artifact_id))
            .await?;
        let body = req.body;
        let input = oc_core::artifact::UpdateInput {
            title: body.title,
            files: oc_core::artifact::js_entries(body.files)
                .into_iter()
                .map(|(k, v)| (k, v.into_bytes()))
                .collect(),
            entry: body.entry,
            session_id: body.session_id,
            complete: false,
        };
        let info = oc_core::artifact::Service::new(&self.app, &loc.location)
            .update(&req.artifact_id, input)
            .await
            .map_err(artifact_error)?;
        conv(&info)
    }

    async fn experimental_artifacts_delete(
        &self,
        ctx: &RequestContext,
        req: ExperimentalArtifactsDeleteRequest,
    ) -> Result<(), ApiError> {
        let loc = self
            .artifact_location(ctx, None, Some(&req.artifact_id))
            .await?;
        oc_core::artifact::Service::new(&self.app, &loc.location)
            .remove(&req.artifact_id)
            .await
            .map_err(artifact_error)
    }

    async fn experimental_artifacts_view(
        &self,
        ctx: &RequestContext,
        req: oc_server::backend::ArtifactViewRequest,
    ) -> Result<oc_server::backend::ArtifactView, ApiError> {
        let loc = self
            .artifact_location(ctx, None, Some(&req.artifact_id))
            .await?;
        let service = oc_core::artifact::Service::new(&self.app, &loc.location);
        if req.bare {
            service.info(&req.artifact_id).map_err(artifact_error)?;
            let prefix = oc_core::artifact::view_url(&req.artifact_id);
            return Ok(oc_server::backend::ArtifactView::Redirect(format!(
                "{prefix}{}",
                req.search
            )));
        }
        match service.read_local_file(&req.artifact_id, req.path.as_deref()) {
            Ok(file) => Ok(oc_server::backend::ArtifactView::File {
                mime: file.mime,
                data: file.bytes.into(),
            }),
            Err(oc_core::artifact::Error::FileMissing { path, .. }) => {
                let message = format!("Artifact file not found: {path}");
                Err(ApiError::file_not_found_message(path, message))
            }
            Err(e) => Err(artifact_error(e)),
        }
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
        _ctx: &RequestContext,
        req: ExperimentalGenerateVideoCreateRequest,
    ) -> Result<GenerateVideoCreateResponse, ApiError> {
        // A standalone API-only backend cannot submit provider jobs. An explicit per-location
        // `experimental.video_generate: false` remains authoritative when a runner is installed.
        let Some(runner) = &self.runner else {
            return Err(ApiError::forbidden(crate::automations::VIDEO_DISABLED));
        };
        let directory = self.app.global.config.display().to_string();
        let location = self.locations.get(&directory).await?;
        if matches!(
            oc_config::fold::video_generate(&location.location.entries),
            Some(oc_config::schema::VideoGenerate::Enabled(false))
        ) {
            return Err(ApiError::forbidden(crate::automations::VIDEO_DISABLED));
        }
        let body = serde_json::to_value(&req.body).map_err(|e| defect(e.to_string()))?;
        let result = runner
            .generate_video_start(&directory, &body)
            .await
            .map_err(generate_error)?;
        from_json(json!({ "data": result }))
    }

    async fn experimental_generate_video_get(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalGenerateVideoGetRequest,
    ) -> Result<GenerateVideoGetResponse, ApiError> {
        let Some(runner) = &self.runner else {
            return Err(ApiError::forbidden(crate::automations::VIDEO_DISABLED));
        };
        let directory = self.app.global.config.display().to_string();
        let location = self.locations.get(&directory).await?;
        if matches!(
            oc_config::fold::video_generate(&location.location.entries),
            Some(oc_config::schema::VideoGenerate::Enabled(false))
        ) {
            return Err(ApiError::forbidden(crate::automations::VIDEO_DISABLED));
        }
        let job = runner
            .generate_video_get(&req.id)
            .map_err(|e| defect(e.to_string()))?
            .ok_or_else(|| {
                ApiError::typed(VideoNotFoundErrorEncoded {
                    video_id: req.id.clone(),
                    message: format!("Video not found: {}", req.id),
                    ..Default::default()
                })
            })?;
        from_json(json!({ "data": job }))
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
        use oc_core::browser::gateway::{self, Upgrade};
        if req.protocol != gateway::STREAM_PROTOCOL_VERSION {
            return Err(ApiError::invalid_request(
                "Unsupported browser tunnel protocol",
            ));
        }
        let loc = self.locations.get(&ctx.location.directory).await?;
        let enabled = oc_config::flag::resolve(
            &loc.location.entries,
            oc_util::version::CHANNEL,
            std::env::var("OPENCODE_FLAGS").ok().as_deref(),
        )
        .get("browser_stream_tunnel")
        .is_some_and(|flag| flag.enabled);
        if !enabled
            || !self
                .app
                .plugins
                .builtin_enabled(&loc.key, oc_core::browser::PLUGIN_ID)
        {
            return Err(ApiError::forbidden("Browser stream tunnels are disabled"));
        }
        let location = oc_schema::types::LocationRef {
            directory: loc.key.clone(),
            workspace_id: ctx.location.workspace_id.clone(),
        };
        let upgrade = Upgrade {
            ticket: req.ticket,
            location,
            session_id: req.session_id,
            connection_id: req.connection_id,
            protocol: req.protocol,
        };
        let binding = self
            .app
            .plugins
            .browsers
            .consume_tunnel_ticket(&upgrade)
            .ok_or_else(|| ApiError::unauthorized("Invalid or expired browser tunnel ticket"))?;
        Ok(Box::new(BrowserTunnelSessionImpl {
            browsers: self.app.plugins.browsers.clone(),
            binding,
        }))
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
        if !self.machines_enabled(ctx).await? {
            return Err(ApiError::Empty(axum::http::StatusCode::NOT_FOUND));
        }
        Ok(Box::new(MachineLinkSessionImpl {
            machines: self.app.machines.clone(),
        }))
    }

    async fn experimental_machine_list(
        &self,
        ctx: &RequestContext,
        _req: ExperimentalMachineListRequest,
    ) -> Result<Vec<MachineInfo>, ApiError> {
        self.require_machines(ctx).await?;
        let list = self
            .app
            .machines
            .list()
            .into_iter()
            .map(map_machine_info)
            .collect();
        Ok(list)
    }

    async fn experimental_machine_add(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMachineAddRequest,
    ) -> Result<MachineInvite, ApiError> {
        use oc_core::machine::{MachinesError, Reach};

        self.require_machines(ctx).await?;
        let reach: Vec<Reach> = req
            .body
            .reach
            .into_iter()
            .map(|r| Reach::Url { url: r.url })
            .collect();
        match self.app.machines.add(&req.body.name) {
            Ok(_) | Err(MachinesError::AlreadyExists { .. }) => {}
            Err(MachinesError::InvalidName { name }) => {
                return Err(ApiError::invalid_request(format!(
                    "Invalid machine name: {name}"
                )));
            }
            Err(err) => return Err(ApiError::defect(err.to_string())),
        }
        let invite = self
            .app
            .machines
            .invite(&req.body.name, reach, req.body.replace.unwrap_or(false))
            .map_err(|err| match err {
                MachinesError::AlreadyPaired { machine } => ApiError::conflict(
                    format!("Machine {machine} is already paired"),
                    Some(machine),
                ),
                MachinesError::NotFound { machine } => {
                    ApiError::typed(MachineNotFoundErrorEncoded {
                        tag: Default::default(),
                        message: format!("Machine not found: {machine}"),
                        machine,
                    })
                }
                other => ApiError::defect(other.to_string()),
            })?;
        Ok(MachineInvite {
            name: invite.name,
            join: invite.join,
            expires: invite.expires,
            reach: invite
                .reach
                .into_iter()
                .map(|r| match r {
                    Reach::Url { url } => MachineReach {
                        r#type: Default::default(),
                        url,
                    }
                    .into(),
                    Reach::Iroh => MachineInviteReachItemIroh {
                        r#type: Default::default(),
                        // No custom relay override: the invite names none, so the peer uses n0's public relays
                        // (`options?.relays` undefined). An empty list would instead mean "direct UDP only".
                        relays: None,
                    }
                    .into(),
                })
                .collect(),
        })
    }

    async fn experimental_machine_remove(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMachineRemoveRequest,
    ) -> Result<(), ApiError> {
        self.require_machines(ctx).await?;
        if !self.app.machines.remove(&req.name) {
            return Err(ApiError::typed(MachineNotFoundErrorEncoded {
                tag: Default::default(),
                message: format!("Machine not found: {}", req.name),
                machine: req.name,
            }));
        }
        Ok(())
    }

    async fn plugin_gui(
        &self,
        ctx: &RequestContext,
        req: PluginGuiRequest,
    ) -> Result<PluginGuiBundle, ApiError> {
        // No plugin ships a `./gui-experimental` bundle to opencode-rs (GUI plugins are desktop-only).
        self.locations.get(&ctx.location.directory).await?;
        Err(ApiError::plugin_not_found(
            req.id.clone(),
            format!(
                "No active plugin with a ./gui-experimental bundle: {}",
                req.id
            ),
        ))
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
        _ctx: &RequestContext,
        req: ExperimentalSessionExportRequest,
    ) -> Result<SessionTransferData, ApiError> {
        let data = oc_core::transfer::export(
            &self.app.bus,
            &self.app.sessions,
            &req.session_id,
            req.sanitize.unwrap_or(false),
        )
        .map_err(|e| match e {
            oc_core::session::SessionError::NotFound(id) => ApiError::session_not_found(id),
            other => ApiError::unknown(format!("failed to export session: {other}")),
        })?;
        from_json(data)
            .map_err(|e| ApiError::unknown(format!("failed to decode session message: {e}")))
    }

    async fn experimental_session_import(
        &self,
        ctx: &RequestContext,
        req: ExperimentalSessionImportRequest,
    ) -> Result<SessionInfo, ApiError> {
        let b = req.body;
        let location = oc_schema::types::LocationRef {
            directory: b
                .location
                .map(|l| l.directory)
                .unwrap_or_else(|| ctx.location.directory.clone()),
            workspace_id: None,
        };
        // Transcripts exported before v2.1 carry older names for native data: the wire stays plain JSON, and
        // the messages are upgraded and then validated as the current shape (`ImportedMessages`).
        let messages = oc_schema::legacy::messages(b.messages);
        if let Some(issue) =
            oc_server::validate::items_issue("Session.Message.Info", "messages", &messages)
        {
            return Err(ApiError::schema("Payload", issue));
        }
        let data = json!({"info": b.info, "messages": messages});
        let directory = location.directory.clone();
        let media_for = || async move {
            // `SessionBlob.enabledFor`: the destination location's config; one that cannot boot keeps media inline.
            self.locations.get(&directory).await.is_ok() && self.app.bus.media_blob(&directory)
        };
        match oc_core::transfer::import(
            &self.app.bus,
            &self.app.sessions,
            &data,
            location,
            media_for,
        )
        .await
        {
            Ok(s) => self.session_api(&s),
            Err(oc_core::transfer::ImportError::Conflict(id)) => Err(ApiError::conflict(
                format!("Session already exists: {id}"),
                Some(id),
            )),
            Err(oc_core::transfer::ImportError::MessageConflict(id)) => Err(ApiError::conflict(
                format!("Session messages already exist: {id}"),
                Some(id),
            )),
            Err(oc_core::transfer::ImportError::Session(e)) => {
                Err(crate::sessions::session_error(e))
            }
            Err(oc_core::transfer::ImportError::Other(e)) => Err(defect_chain(e)),
        }
    }

    async fn provider_list(
        &self,
        ctx: &RequestContext,
        _req: ProviderListRequest,
    ) -> Result<Vec<ProviderInfo>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let catalog = self.catalog(&loc).await?;
        catalog
            .available_providers()
            .into_iter()
            .map(conv)
            .collect()
    }

    async fn provider_get(
        &self,
        ctx: &RequestContext,
        req: ProviderGetRequest,
    ) -> Result<ProviderInfo, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let catalog = self.catalog(&loc).await?;
        match catalog.provider(&req.provider_id) {
            Some(p) => conv(p),
            None => Err(ApiError::provider_not_found(req.provider_id)),
        }
    }

    // ---- integration ----------------------------------------------------------------------------

    async fn integration_list(
        &self,
        ctx: &RequestContext,
        _req: IntegrationListRequest,
    ) -> Result<Vec<IntegrationInfo>, ApiError> {
        let integrations = self.integrations_ready(ctx).await?;
        // `integration.connect` decides which integrations are listed; MCP logins are never filtered.
        let statements = self.statements(&ctx.location.directory).await?;
        let list = integrations.list().await.map_err(integration_error)?;
        list.iter()
            .filter(|i| {
                is_mcp_integration(i)
                    || oc_config::policy::connect_denial(&statements, &i.id).is_none()
            })
            .map(conv)
            .collect()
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
        let loc = self.locations.get(&ctx.location.directory).await?;
        // Well-known sources are integrations keyed by their origin as entered.
        let id = req.body.url.trim_end_matches('/');
        self.require_connectable(
            &loc.key,
            &self.models().integrations_for(Some(&loc.key)),
            id,
        )
        .await?;
        let entry =
            self.wellknown.add(&req.body.url).await.map_err(|e| {
                ApiError::invalid_request(e.message).with_kind("well_known_discovery")
            })?;
        // `Integration.reload()`: register the new source's login method.
        oc_ai::credentials::wellknown::register(
            &self.models().integrations_for(Some(&loc.key)),
            &[entry],
        );
        Ok(())
    }

    async fn integration_connect_key(
        &self,
        ctx: &RequestContext,
        req: IntegrationConnectKeyRequest,
    ) -> Result<(), ApiError> {
        let integrations = self.integrations_ready(ctx).await?;
        self.require_connectable(&ctx.location.directory, &integrations, &req.integration_id)
            .await?;
        self.integration(&integrations, &req.integration_id).await?;
        let answer = req.body.answer.map(conv).transpose()?;
        integrations
            .connect_key(&req.integration_id, &req.body.key, answer, req.body.label)
            .await
            .map_err(authorization_error)
    }

    async fn integration_connect_external(
        &self,
        ctx: &RequestContext,
        req: IntegrationConnectExternalRequest,
    ) -> Result<(), ApiError> {
        let integrations = self.integrations_ready(ctx).await?;
        self.require_connectable(&ctx.location.directory, &integrations, &req.integration_id)
            .await?;
        self.integration(&integrations, &req.integration_id).await?;
        let answer = req.body.answer.map(conv).transpose()?;
        integrations
            .connect_external(
                &req.integration_id,
                &req.body.method_id,
                answer,
                req.body.label,
            )
            .await
            .map_err(authorization_error)
    }

    async fn integration_oauth_connect(
        &self,
        ctx: &RequestContext,
        req: IntegrationOauthConnectRequest,
    ) -> Result<IntegrationAttemptEncoded, ApiError> {
        let integrations = self.integrations_ready(ctx).await?;
        self.require_connectable(&ctx.location.directory, &integrations, &req.integration_id)
            .await?;
        let input = oc_ai::credentials::integration::OAuthConnect {
            integration_id: req.integration_id,
            method_id: req.body.method_id,
            answer: req.body.answer.map(conv).transpose()?,
            label: req.body.label,
        };
        let attempt = integrations
            .connect_oauth(input)
            .await
            .map_err(authorization_error)?;
        conv(attempt)
    }

    async fn integration_oauth_status(
        &self,
        ctx: &RequestContext,
        req: IntegrationOauthStatusRequest,
    ) -> Result<IntegrationAttemptStatus, ApiError> {
        let integrations = self.integrations_ready(ctx).await?;
        self.integration(&integrations, &req.integration_id).await?;
        match integrations.oauth_status(&req.integration_id, &req.attempt_id) {
            Ok(s) => conv(s),
            Err(_) => Err(attempt_not_found(
                &req.integration_id,
                &req.attempt_id,
                "OAuth",
            )),
        }
    }

    async fn integration_oauth_cancel(
        &self,
        ctx: &RequestContext,
        req: IntegrationOauthCancelRequest,
    ) -> Result<(), ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        self.models()
            .integrations_for(Some(&loc.key))
            .cancel_oauth(&req.integration_id, &req.attempt_id);
        Ok(())
    }

    async fn integration_oauth_complete(
        &self,
        ctx: &RequestContext,
        req: IntegrationOauthCompleteRequest,
    ) -> Result<(), ApiError> {
        let integrations = self.integrations_ready(ctx).await?;
        self.integration(&integrations, &req.integration_id).await?;
        integrations
            .complete_oauth(&req.integration_id, &req.attempt_id, req.body.code)
            .await
            .map_err(|e| match e {
                oc_ai::credentials::integration::IntegrationError::AttemptNotFound {
                    integration_id,
                    attempt_id,
                } => attempt_not_found(&integration_id, &attempt_id, "OAuth"),
                oc_ai::credentials::integration::IntegrationError::CodeRequired { .. } => {
                    ApiError::invalid_request("Authorization code is required")
                        .with_kind("integration_code_required")
                }
                // A failure shows its cause's message, such as a rejected pasted redirect URL.
                other => authorization_error(other),
            })
    }

    async fn integration_command_connect(
        &self,
        ctx: &RequestContext,
        req: IntegrationCommandConnectRequest,
    ) -> Result<IntegrationCommandAttempt, ApiError> {
        let integrations = self.integrations_ready(ctx).await?;
        self.require_connectable(&ctx.location.directory, &integrations, &req.integration_id)
            .await?;
        let info = self.integration(&integrations, &req.integration_id).await?;
        let has = info
            .methods
            .iter()
            .any(|m| m.kind() == "command" && m.id() == Some(req.body.method_id.as_str()));
        if !has {
            return Err(ApiError::integration_method_not_found(
                &req.integration_id,
                &req.body.method_id,
            ));
        }
        // The location's registry: it holds the wellknown login methods and answers the status polls.
        let attempt = integrations
            .connect_command(&req.integration_id, &req.body.method_id, req.body.label)
            .await
            .map_err(authorization_error)?;
        conv(attempt)
    }

    async fn integration_command_status(
        &self,
        ctx: &RequestContext,
        req: IntegrationCommandStatusRequest,
    ) -> Result<IntegrationCommandAttemptStatus, ApiError> {
        let integrations = self.integrations_ready(ctx).await?;
        self.integration(&integrations, &req.integration_id).await?;
        match integrations.command_status(&req.integration_id, &req.attempt_id) {
            Ok(s) => conv(s),
            Err(_) => Err(attempt_not_found(
                &req.integration_id,
                &req.attempt_id,
                "Command",
            )),
        }
    }

    async fn integration_command_cancel(
        &self,
        ctx: &RequestContext,
        req: IntegrationCommandCancelRequest,
    ) -> Result<(), ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        self.models()
            .integrations_for(Some(&loc.key))
            .cancel_command(&req.integration_id, &req.attempt_id);
        Ok(())
    }

    // ---- mcp ----------------------------------------------------------------------------------

    async fn mcp_list(
        &self,
        ctx: &RequestContext,
        _req: McpListRequest,
    ) -> Result<Vec<McpServer>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let Some(m) = self.mcp(&loc).await else {
            return Ok(vec![]);
        };
        m.servers().into_iter().map(conv).collect()
    }

    async fn mcp_resource_catalog(
        &self,
        ctx: &RequestContext,
        _req: McpResourceCatalogRequest,
    ) -> Result<McpResourceCatalog, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let Some(m) = self.mcp(&loc).await else {
            return Ok(McpResourceCatalog {
                resources: vec![],
                templates: vec![],
            });
        };
        conv(m.resource_catalog().await)
    }

    async fn experimental_mcp_add(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMcpAddRequest,
    ) -> Result<(), ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let Some(m) = self.mcp(&loc).await else {
            return Err(unavailable("mcp"));
        };
        let config: oc_mcp::ServerConfig = conv(req.body.config)?;
        m.add(&req.server, config).await;
        Ok(())
    }

    async fn experimental_mcp_remove(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMcpRemoveRequest,
    ) -> Result<(), ApiError> {
        let m = self.mcp_for(ctx, &req.server).await?;
        m.remove(&req.server)
            .await
            .map_err(|e| mcp_error(&req.server, e))
    }

    async fn experimental_mcp_connect(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMcpConnectRequest,
    ) -> Result<(), ApiError> {
        let m = self.mcp_for(ctx, &req.server).await?;
        m.connect(&req.server)
            .await
            .map_err(|e| mcp_error(&req.server, e))
    }

    async fn experimental_mcp_disconnect(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMcpDisconnectRequest,
    ) -> Result<(), ApiError> {
        let m = self.mcp_for(ctx, &req.server).await?;
        m.disconnect(&req.server)
            .await
            .map_err(|e| mcp_error(&req.server, e))
    }

    async fn experimental_mcp_client(
        &self,
        ctx: &RequestContext,
        req: oc_server::McpClientAttachRequest,
    ) -> Result<oc_server::McpClientAttachment, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let Some(m) = self.mcp(&loc).await else {
            return Err(unavailable("mcp"));
        };
        Ok(crate::client_mcp::attach(
            m,
            req.name,
            loc.key.clone(),
            self.app.bus.subscribe(),
        ))
    }

    // ---- credential ---------------------------------------------------------------------------

    async fn credential_list(
        &self,
        _ctx: &RequestContext,
        _req: CredentialListRequest,
    ) -> Result<Vec<CredentialEntry>, ApiError> {
        let items = self.credentials().all().await.map_err(defect)?;
        credential_entries(&items)
            .into_iter()
            .map(from_json)
            .collect()
    }

    async fn credential_create(
        &self,
        _ctx: &RequestContext,
        req: CredentialCreateRequest,
    ) -> Result<CredentialEntry, ApiError> {
        // Credentials are global, so `integration.connect` is read from the global config location, which carries
        // managed policy, the Console document and user config.
        // Upstream does not wait for that location's plugins: one it boots announces its boot after this request's
        // credential events.
        let global = self.app.global.config.display().to_string();
        let loc = self.locations.get_activating(&global).await?;
        let created = self.credential_create_at(&loc, req).await;
        self.locations.finish_boot(&global).await;
        created
    }

    async fn credential_update(
        &self,
        _ctx: &RequestContext,
        req: CredentialUpdateRequest,
    ) -> Result<(), ApiError> {
        let update = oc_ai::credentials::CredentialUpdate {
            label: Some(req.body.label),
            value: None,
        };
        self.credentials()
            .update(&req.credential_id, update)
            .await
            .map_err(defect)
    }

    async fn credential_remove(
        &self,
        _ctx: &RequestContext,
        req: CredentialRemoveRequest,
    ) -> Result<(), ApiError> {
        // Removal goes through the integration registry so a sign-in method can revoke the credential remotely
        // first. Credentials are global: the registry is the global config location's. Like upstream, nothing waits
        // for that location's plugins: one it boots announces its boot after this request's credential events, and
        // a method its plugins have not registered yet does not revoke.
        let global = self.app.global.config.display().to_string();
        let loc = self.locations.get_activating(&global).await?;
        let integrations = self.models().integrations_for(Some(&loc.key));
        let removed = integrations
            .remove_connection(&req.credential_id)
            .await
            .map_err(integration_error);
        self.locations.finish_boot(&global).await;
        removed
    }

    async fn credential_activate(
        &self,
        _ctx: &RequestContext,
        req: CredentialActivateRequest,
    ) -> Result<(), ApiError> {
        self.credentials()
            .activate(&req.credential_id)
            .await
            .map_err(defect)
    }

    // ---- debug --------------------------------------------------------------------------------

    /// `debug.heapDump`. Upstream writes a V8 heap snapshot (`HeapSnapshot.write`): the
    /// requested directory or the server log directory, created when missing, file
    /// `heap-<pid>-<ISO timestamp with separators stripped>.heapsnapshot` created
    /// owner-only, memory read just before writing. opencode-rs has no JavaScript heap to
    /// serialize, so the file carries a minimal well-formed V8 snapshot document
    /// instead of a real heap graph (the snapshot contents are inherently
    /// runtime-specific; the API behavior — path, pid, memory, file — matches).
    async fn debug_heap_dump(
        &self,
        _ctx: &RequestContext,
        req: DebugHeapDumpRequest,
    ) -> Result<DebugHeapDumpResponse, ApiError> {
        if let Some(directory) = &req.directory
            && !std::path::Path::new(directory).has_root()
        {
            return Err(
                ApiError::invalid_request("directory must be an absolute path")
                    .with_field("directory"),
            );
        }
        let directory = req
            .directory
            .as_deref()
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| self.app.global.log.clone());
        let fail = |e: std::io::Error| {
            ApiError::unknown_with_message(format!("Failed to write heap snapshot: {e}"))
        };
        std::fs::create_dir_all(&directory).map_err(fail)?;
        let stamp = chrono::Utc::now()
            .format("%Y-%m-%dT%H%M%S%.3fZ")
            .to_string();
        let file = directory.join(format!("heap-{}-{stamp}.heapsnapshot", std::process::id()));
        let memory = process_memory_usage();
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut handle = options.open(&file).map_err(fail)?;
        use std::io::Write;
        writeln!(handle, "{}", minimal_heap_snapshot()).map_err(fail)?;
        Ok(DebugHeapDumpResponse {
            path: file.display().to_string(),
            pid: std::process::id() as i64,
            memory,
        })
    }

    // ---- project ------------------------------------------------------------------------------

    async fn project_list(
        &self,
        _ctx: &RequestContext,
        req: ProjectListRequest,
    ) -> Result<Vec<Project>, ApiError> {
        // No location middleware since 2.2: listing neither boots nor unarchives the caller's project.
        oc_core::project::list(&self.app.bus, req.archived == Some(true))
            .map_err(defect)?
            .into_iter()
            .map(from_json)
            .collect()
    }

    async fn project_update(
        &self,
        _ctx: &RequestContext,
        req: ProjectUpdateRequest,
    ) -> Result<Project, ApiError> {
        let id = req.project_id.clone();
        let not_found = || ApiError::project_not_found(&id);
        let b = req.body;
        let now = crate::util::now_ms();
        let mut sets: Vec<String> = Vec::new();
        let mut args: Vec<rusqlite::types::Value> = Vec::new();
        use rusqlite::types::Value as Sql;
        let opt = |s: &str| {
            if s.is_empty() {
                Sql::Null
            } else {
                Sql::Text(s.to_string())
            }
        };
        if let Some(c) = &b.canonical {
            sets.push("worktree = ?".into());
            args.push(Sql::Text(c.clone()));
        }
        if let Some(n) = &b.name {
            sets.push("name = ?".into());
            args.push(opt(n));
        }
        if let Some(icon) = &b.icon {
            if let Some(o) = &icon.r#override {
                sets.push("icon_url_override = ?".into());
                args.push(opt(o));
            }
            if let Some(c) = &icon.color {
                sets.push("icon_color = ?".into());
                args.push(opt(c));
            }
        }
        if let Some(commands) = &b.commands
            && let Some(start) = &commands.start
        {
            sets.push("commands = ?".into());
            args.push(if start.is_empty() {
                Sql::Null
            } else {
                Sql::Text(json!({"start": start}).to_string())
            });
        }
        sets.push("time_updated = ?".into());
        args.push(Sql::Integer(now));
        args.push(Sql::Text(id.clone()));
        let sql = format!("UPDATE project SET {} WHERE id = ?", sets.join(", "));
        let n = self
            .app
            .db
            .with(|c| c.execute(&sql, rusqlite::params_from_iter(args.iter())))
            .map_err(|_| not_found())?;
        if n == 0 {
            return Err(not_found());
        }
        let info = oc_core::project::get(&self.app.bus, &id)
            .map_err(|_| not_found())?
            .ok_or_else(not_found)?;
        self.app.bus.publish("project.updated", info.clone(), None);
        from_json(info)
    }

    // ---- permission ---------------------------------------------------------------------------

    async fn permission_request_list(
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

    async fn permission_saved_list(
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

    async fn permission_saved_update(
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

    async fn permission_saved_remove(
        &self,
        _ctx: &RequestContext,
        req: PermissionSavedRemoveRequest,
    ) -> Result<(), ApiError> {
        store::remove_saved_permission(&self.app.db, &req.id).map_err(defect)
    }

    async fn session_permission_create(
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

    async fn session_permission_list(
        &self,
        _ctx: &RequestContext,
        req: SessionPermissionListRequest,
    ) -> Result<Vec<PermissionRequest>, ApiError> {
        self.session_scope(&req.session_id).await?;
        self.app
            .permissions
            .for_session(&req.session_id)
            .into_iter()
            .map(conv)
            .collect()
    }

    async fn session_permission_get(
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

    async fn session_permission_reply(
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
        let loc = self.locations.get(&ctx.location.directory).await?;
        crate::fs::blocking_read(move || {
            crate::fs::list(&loc.key, req.path.as_deref())?
                .into_iter()
                .map(from_json)
                .collect()
        })
        .await
    }

    async fn fs_find(
        &self,
        ctx: &RequestContext,
        req: FsFindRequest,
    ) -> Result<Vec<FileSystemEntry>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let kind = req.r#type.map(|t| match t {
            FsFindType::File => "file",
            FsFindType::Directory => "directory",
        });
        let root = std::path::PathBuf::from(&loc.key);
        let vcs = loc.vcs().is_some();
        let query = req.query;
        let limit = req.limit;
        let found =
            crate::fs::blocking_read(move || Ok(crate::fs::find(root, &query, kind, limit, vcs)))
                .await?;
        found.into_iter().map(from_json).collect()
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
        let loc = self.locations.get(&ctx.location.directory).await?;
        // Same confinement as read: the file must exist inside the location.
        let read_loc = loc.clone();
        let path = req.body.path.clone();
        crate::fs::blocking_read(move || crate::fs::read(&read_loc, &read_loc.key, &path)).await?;
        let location = oc_schema::types::LocationRef {
            directory: loc.key.clone(),
            workspace_id: ctx.location.workspace_id.clone(),
        };
        let file = oc_git::paths::resolve(std::path::Path::new(&loc.key), &req.body.path);
        self.file_watch.watch(&location, &file).map_err(|error| {
            ApiError::service_unavailable(error.to_string(), Some("filewatcher".into()))
        })
    }

    async fn experimental_fs_unwatch(
        &self,
        ctx: &RequestContext,
        req: ExperimentalFsUnwatchRequest,
    ) -> Result<(), ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let location = oc_schema::types::LocationRef {
            directory: loc.key.clone(),
            workspace_id: ctx.location.workspace_id.clone(),
        };
        self.file_watch.unwatch(
            &location,
            &oc_git::paths::resolve(std::path::Path::new(&loc.key), &req.body.path),
        );
        Ok(())
    }

    // ---- command / skill / reference ----------------------------------------------------------

    async fn command_list(
        &self,
        ctx: &RequestContext,
        _req: CommandListRequest,
    ) -> Result<Vec<CommandInfo>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        self.commands(&loc)
            .await
            .into_iter()
            .map(|(name, (description, _))| {
                let mut v = json!({"name": name});
                if let Some(d) = description {
                    v["description"] = json!(d);
                }
                from_json(v)
            })
            .collect()
    }

    async fn skill_list(
        &self,
        ctx: &RequestContext,
        _req: SkillListRequest,
    ) -> Result<Vec<SkillInfo>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let skills = self.skills(&loc).await;
        skills
            .iter()
            .map(|s| from_json(crate::catalog::skill_json(s)))
            .collect()
    }

    async fn reference_list(
        &self,
        ctx: &RequestContext,
        _req: ReferenceListRequest,
    ) -> Result<Vec<ReferenceInfo>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        self.app
            .plugins
            .references(&loc.location, &self.app.global)
            .await
            .iter()
            .map(|r| from_json(r.to_json()))
            .collect()
    }

    // ---- rpc ----------------------------------------------------------------------------------

    async fn rpc_call(
        &self,
        ctx: &RequestContext,
        req: RpcCallRequest,
    ) -> Result<RpcOutput, ApiError> {
        let (loc, booted) = self.locations.get_booting(&ctx.location.directory).await?;
        // `Rpc.call` (server/src/handlers/rpc.ts); 2.2.7 no longer waits for the location's plugins. A call that
        // boots the location runs before its built-in plugins activated and registered their RPCs
        // (core/src/rpc.ts: no registration, `rpc.unavailable`).
        let builtin = req.rpc_id == oc_core::goal::RPC_ID || req.rpc_id == oc_core::browser::RPC_ID;
        if booted && builtin {
            return Err(ApiError::rpc(
                "rpc.unavailable".to_string(),
                format!("RPC is unavailable: {}", req.rpc_id),
                None,
            ));
        }
        let location = oc_plugin::LocationRef::new(loc.key.clone());
        let input = req
            .body
            .input
            .clone()
            .map(|v| serde_json::to_value(v).unwrap_or(Value::Null))
            .unwrap_or(Value::Null);
        // The built-in goal plugin's RPC: its `get` answers `{"output": null}` for a session without a goal.
        if req.rpc_id == oc_core::goal::RPC_ID
            && self
                .app
                .plugins
                .builtin_enabled(&loc.key, oc_core::goal::PLUGIN_ID)
        {
            return match oc_core::goal::rpc(&self.app.db, &req.method, &input) {
                // Built directly: decoding would turn a `null` output into an absent one.
                Ok(output) => Ok(RpcOutput {
                    output: Some(output),
                }),
                Err((kind, message)) if kind == "rpc.internal" => {
                    Err(ApiError::rpc_internal(kind, message))
                }
                Err((kind, message)) => Err(ApiError::rpc(kind, message, None)),
            };
        }
        // The built-in browser plugin's RPC. `attach` stays pending while the desktop is attached; the
        // request going away (the desktop disconnecting) drops this future, which detaches it.
        if req.rpc_id == oc_core::browser::RPC_ID
            && self
                .app
                .plugins
                .builtin_enabled(&loc.key, oc_core::browser::PLUGIN_ID)
        {
            let at = oc_schema::types::LocationRef {
                directory: loc.key.clone(),
                workspace_id: ctx.location.workspace_id.clone(),
            };
            let tunnel_enabled = oc_config::flag::resolve(
                &loc.location.entries,
                oc_util::version::CHANNEL,
                std::env::var("OPENCODE_FLAGS").ok().as_deref(),
            )
            .get("browser_stream_tunnel")
            .is_some_and(|flag| flag.enabled);
            return match self
                .app
                .plugins
                .browsers
                .call_with_tunnel_flag(
                    &loc.key,
                    &at,
                    &req.method,
                    input,
                    Some(&oc_server::validate::schema_issue),
                    tunnel_enabled,
                )
                .await
            {
                Ok(Value::Null) => from_json(json!({})),
                Ok(output) => from_json(json!({ "output": output })),
                Err(f) => Err(ApiError::rpc(f.kind, f.message, f.data)),
            };
        }
        let result = match self.app.plugins.host() {
            Some(host) => {
                host.rpc_call(&location, &req.rpc_id, &req.method, input)
                    .await
            }
            None => Err(oc_plugin::RpcFailure {
                kind: "rpc.unavailable".into(),
                message: format!("RPC is unavailable: {}", req.rpc_id),
                data: None,
            }),
        };
        match result {
            Ok(Value::Null) => from_json(json!({})),
            Ok(output) => from_json(json!({ "output": output })),
            Err(f) if f.kind == "rpc.invalid_output" || f.kind == "rpc.internal" => {
                Err(ApiError::rpc_internal(f.kind, f.message))
            }
            Err(f) => Err(ApiError::rpc(f.kind, f.message, f.data)),
        }
    }

    // ---- events -------------------------------------------------------------------------------

    async fn event_subscribe(
        &self,
        _ctx: &RequestContext,
        _req: EventSubscribeRequest,
    ) -> Result<EventSubscription, ApiError> {
        let rx = self.app.bus.subscribe();
        let stream = futures::stream::unfold(rx, |mut rx| async move {
            match rx.recv().await {
                Ok(env) => Some((serde_json::to_value(&*env).unwrap_or(Value::Null), rx)),
                // A lagging subscriber is dropped (volatile feed): end the response.
                Err(_) => None,
            }
        });
        Ok(EventSubscription::Stream(stream.boxed()))
    }

    // ---- pty / shell / persistent pty (TODO(core)) --------------------------------------------

    async fn pty_list(
        &self,
        ctx: &RequestContext,
        _req: PtyListRequest,
    ) -> Result<Vec<Pty>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let owned = self.pty_owner.lock().clone();
        self.app
            .ptys
            .list()
            .into_iter()
            .filter(|p| owned.get(&p.id) == Some(&loc.key))
            .map(conv)
            .collect()
    }

    async fn pty_create(
        &self,
        ctx: &RequestContext,
        req: PtyCreateRequest,
    ) -> Result<Pty, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let b = req.body;
        // `{...body.env, ...PtyEnvironment.get()}` — the PTY environment contributes nothing locally.
        let input = oc_core::pty::CreateInput {
            command: b.command,
            args: b.args,
            cwd: b.cwd.filter(|c| !c.is_empty()),
            title: b.title,
            env: b.env.map(|e| e.into_iter().collect()),
        };
        let shell = oc_tools::shell::select::resolve(
            oc_tools::shell::select::Priority::Config,
            oc_config::fold::shell(&loc.location.entries),
            Some(&self.app.global.bin),
        );
        let info = self
            .app
            .ptys
            .create(input, &loc.key, &ctx.location.directory, &shell)
            .map_err(|e| ApiError::defect(e.to_string()))?;
        self.pty_owner
            .lock()
            .insert(info.id.clone(), loc.key.clone());
        conv(info)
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
        self.owned_pty(ctx, &req.pty_id).await?;
        let size = req.body.size.map(|s| {
            (
                s.rows.clamp(1, u16::MAX as i64) as u16,
                s.cols.clamp(1, u16::MAX as i64) as u16,
            )
        });
        conv(
            self.app
                .ptys
                .update(&req.pty_id, req.body.title, size)
                .map_err(pty_error)?,
        )
    }

    async fn pty_remove(
        &self,
        ctx: &RequestContext,
        req: PtyRemoveRequest,
    ) -> Result<(), ApiError> {
        self.owned_pty(ctx, &req.pty_id).await?;
        self.app.ptys.remove(&req.pty_id).map_err(pty_error)?;
        self.pty_owner.lock().remove(&req.pty_id);
        Ok(())
    }

    async fn pty_connect(
        &self,
        ctx: &RequestContext,
        req: oc_server::PtyAttachRequest,
    ) -> Result<oc_server::PtyAttachment, ApiError> {
        self.owned_pty(ctx, &req.pty_id).await?;
        let mut attachment =
            self.app
                .ptys
                .attach(&req.pty_id, req.cursor)
                .map_err(|e| match e {
                    oc_core::pty::PtyError::Exited(_) => ApiError::pty_exited(),
                    other => pty_error(other),
                })?;
        let rx = std::mem::replace(&mut attachment.rx, tokio::sync::mpsc::unbounded_channel().1);
        let replay = std::mem::take(&mut attachment.replay);
        let cursor = attachment.cursor as i64;
        let attachment = Arc::new(attachment);
        let live = attachment.clone();
        // Chunks queue until the socket has sent the replay; the first poll goes live.
        let output = futures::stream::unfold((rx, Some(live)), |(mut rx, activate)| async move {
            if let Some(a) = &activate {
                a.activate();
            }
            match rx.recv().await {
                Some(oc_core::pty::Chunk::Data(d)) => Some((d, (rx, None))),
                Some(oc_core::pty::Chunk::End(_)) | None => None,
            }
        })
        .boxed();
        // `holdLocation`: the socket closes with 1012 when the PTY's location shuts down.
        let owner = self
            .pty_owner
            .lock()
            .get(&req.pty_id)
            .cloned()
            .unwrap_or_default();
        let mut events = self.app.bus.subscribe();
        let shutdown = futures::FutureExt::boxed(async move {
            loop {
                match events.recv().await {
                    Ok(e)
                        if e.kind == "location.shutdown"
                            && e.location.as_ref().is_some_and(|l| l.directory == owner) =>
                    {
                        return;
                    }
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => futures::future::pending::<()>().await,
                }
            }
        });
        Ok(oc_server::PtyAttachment {
            replay,
            cursor,
            output,
            control: Arc::new(PtyHandle(attachment)),
            shutdown: Some(shutdown),
        })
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

    async fn experimental_persistent_pty_list(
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

    async fn experimental_persistent_pty_create(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalPersistentPtyCreateRequest,
    ) -> Result<PersistentPtyInfo, ApiError> {
        let pty = self.persistent().await;
        let input: oc_persistent_pty::types::CreateInput = conv(req.body)?;
        conv(
            pty.create(&req.session_id, input)
                .await
                .map_err(persistent_error)?,
        )
    }

    async fn experimental_persistent_pty_shutdown(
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

    async fn experimental_persistent_pty_handoff(
        &self,
        _ctx: &RequestContext,
        _req: ExperimentalPersistentPtyHandoffRequest,
    ) -> Result<ExperimentalPersistentPtyHandoffResponse, ApiError> {
        let handoff = self.prepare_pty_handoff().await.map_err(persistent_error)?;
        Ok(ExperimentalPersistentPtyHandoffResponse {
            handoff: handoff.map(conv).transpose()?,
        })
    }

    async fn experimental_persistent_pty_get(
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

    async fn experimental_persistent_pty_update(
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

    async fn experimental_persistent_pty_remove(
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

    async fn experimental_persistent_pty_snapshot(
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
        _req: ShellListRequest,
    ) -> Result<Vec<ShellInfo>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        // Booting the location's Shell takes back the commands the daemon still runs for it.
        let directory = loc.location.directory.to_string_lossy().into_owned();
        self.shell()
            .recover(
                &directory,
                ctx.location.workspace_id.as_deref(),
                loc.project_id(),
            )
            .await;
        let owned = self.shell_owner.lock().clone();
        let shell = self.shell();
        shell
            .list()
            .into_iter()
            .filter(|s| match owned.get(&s.id) {
                Some(owner) => owner == &loc.key,
                None => shell
                    .location_of(&s.id)
                    .is_some_and(|l| l.directory == directory),
            })
            .map(conv)
            .collect()
    }

    async fn shell_create(
        &self,
        ctx: &RequestContext,
        req: ShellCreateRequest,
    ) -> Result<ShellInfo, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let b = req.body;
        let metadata: oc_schema::Metadata = b.metadata.map(conv).transpose()?.unwrap_or_default();
        // Session environment when the command belongs to a session, else the process environment.
        let session_env = metadata
            .get("sessionID")
            .and_then(Value::as_str)
            .filter(|s| s.starts_with("ses"))
            .and_then(|s| self.app.environments.lock().get(s).cloned());
        let mut env: std::collections::HashMap<String, String> =
            session_env.unwrap_or_else(|| std::env::vars().collect());
        env.insert("TERM".into(), "xterm-256color".into());
        env.insert("OPENCODE_TERMINAL".into(), "1".into());
        let mut invocation = oc_tools::host::ShellInvocation {
            command: b.command,
            cwd: b
                .cwd
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| loc.key.clone()),
            timeout: b.timeout.unwrap_or(0).max(0) as u64,
            shell: oc_tools::shell::select::resolve(
                oc_tools::shell::select::Priority::Config,
                oc_config::fold::shell(&loc.location.entries),
                Some(&self.app.global.bin),
            ),
            env,
        };
        self.app
            .plugins
            .shell_before(&loc.key, &mut invocation)
            .await
            .map_err(ApiError::defect)?;
        // Core errors become defects (500), like upstream's `Effect.orDie`.
        let placement = oc_tools::shell::daemon::Placement {
            project_id: loc.project_id().to_string(),
            directory: loc.location.directory.to_string_lossy().into_owned(),
            workspace_id: ctx.location.workspace_id.clone(),
            tool_call: None,
            waited: false,
        };
        let info = self
            .shell()
            .create(&invocation, metadata, &placement)
            .await
            .map_err(ApiError::defect)?;
        self.shell_owner
            .lock()
            .insert(info.id.clone(), loc.key.clone());
        conv(info)
    }

    async fn shell_get(
        &self,
        ctx: &RequestContext,
        req: ShellGetRequest,
    ) -> Result<ShellInfo, ApiError> {
        self.owned_shell(ctx, &req.id).await?;
        conv(
            self.shell()
                .get(&req.id)
                .map_err(|_| ApiError::shell_not_found(&req.id))?,
        )
    }

    async fn shell_remove(
        &self,
        ctx: &RequestContext,
        req: ShellRemoveRequest,
    ) -> Result<(), ApiError> {
        // Missing is a no-op.
        if self.owned_shell(ctx, &req.id).await.is_ok() {
            let _ = self.shell().remove(&req.id);
            self.shell_owner.lock().remove(&req.id);
        }
        Ok(())
    }

    async fn shell_output(
        &self,
        ctx: &RequestContext,
        req: ShellOutputRequest,
    ) -> Result<ShellOutputData, ApiError> {
        self.owned_shell(ctx, &req.id).await?;
        let page = self
            .shell()
            .output(
                &req.id,
                req.cursor.map(|c| c.max(0) as u64),
                req.limit.map(|l| l.max(0) as u64),
            )
            .map_err(|_| ApiError::shell_not_found(&req.id))?;
        conv(page)
    }

    // ---- worktree -----------------------------------------------------------------------------

    async fn worktree_create(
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

    async fn worktree_refresh(
        &self,
        _ctx: &RequestContext,
        req: WorktreeRefreshRequest,
    ) -> Result<(), ApiError> {
        let strategies = self.worktree_strategies(&req.body.project_id).await;
        oc_core::worktree::refresh(&self.app.bus, &req.body.project_id, &strategies)
            .await
            .map_err(worktree_error)
    }

    async fn worktree_remove(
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

    async fn experimental_session_stats(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalSessionStatsRequest,
    ) -> Result<SessionStatsInfo, ApiError> {
        let tz_name = req.timezone.clone().unwrap_or_else(|| "UTC".into());
        let Some(timezone) = crate::stats::parse_timezone(&tz_name) else {
            return Err(ApiError::invalid_request(format!(
                "Invalid time zone: {tz_name}"
            )));
        };
        // `NumberFromString` decodes unparsable input to NaN, which upstream's stats query turns into a
        // defect (500 `UnknownError` with a ref).
        if req.from.is_some_and(f64::is_nan) || req.to.is_some_and(f64::is_nan) {
            return Err(ApiError::defect("stats range is NaN"));
        }
        let input = crate::stats::Input {
            from: req.from.map(|f| f as i64),
            to: req.to.map(|t| t as i64),
            project: req.project,
            timezone,
            tools: match req.tools {
                Some(ExperimentalSessionStatsTools::None) => crate::stats::ToolMode::None,
                Some(ExperimentalSessionStatsTools::Detail) => crate::stats::ToolMode::Detail,
                _ => crate::stats::ToolMode::Summary,
            },
        };
        let db = self.app.db.clone();
        let result = tokio::task::spawn_blocking(move || crate::stats::get(&db, input))
            .await
            .map_err(defect)?
            .map_err(defect)?;
        match result {
            Ok(v) => from_json(v),
            Err(_) => Err(ApiError::invalid_request(
                "Stats range must end after it starts",
            )),
        }
    }

    async fn worktree_list(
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

    // ---- vcs ----------------------------------------------------------------------------------

    async fn vcs_init(&self, ctx: &RequestContext, req: VcsInitRequest) -> Result<(), ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let provider = req.provider.unwrap_or_else(|| "git".into());
        let directory = loc.project_directory().to_path_buf();
        if !directory.is_dir() {
            return Err(
                ApiError::invalid_request("Project directory does not exist")
                    .with_field("location"),
            );
        }
        if loc.vcs().is_some() {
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

    async fn vcs_get(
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

    async fn vcs_base(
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
        let vcs = self.vcs(ctx).await?;
        let limit = req.limit.unwrap_or(50).clamp(0, 100) as u64;
        Ok(vcs
            .branches(&oc_git::vcs::BranchOptions {
                search: req.search,
                limit: Some(limit),
            })
            .await)
    }

    async fn vcs_diff(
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

    // ---- debug / migration --------------------------------------------------------------------

    async fn debug_location_list(
        &self,
        _ctx: &RequestContext,
        _req: DebugLocationListRequest,
    ) -> Result<Vec<LocationPublicRef>, ApiError> {
        self.locations
            .keys()
            .into_iter()
            .map(|k| from_json(json!({"directory": k})))
            .collect()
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
        _ctx: &RequestContext,
        _req: ExperimentalMigrationV1StatusRequest,
    ) -> Result<ExperimentalMigrationV1StatusResponse, ApiError> {
        // V1 → V2 history import status (`V1Migration.status()`); the import itself starts with the server.
        let status = oc_core::v1_import::Importer::global()
            .status(&self.app.db)
            .map_err(defect)?;
        from_json(status.to_json())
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
        let loc = self.locations.get(&ctx.location.directory).await?;
        let websearch = self.configure_websearch(&loc);
        use oc_tools::websearch::WebSearchError as W;
        match websearch
            .query(
                &req.body.query,
                req.body.provider_id.as_deref(),
                None,
                &|_| {},
            )
            .await
        {
            Ok(r) => conv(r),
            Err(W::ProviderRequired) => {
                Err(ApiError::invalid_request("Web search provider is required")
                    .with_kind("websearch_provider_required")
                    .with_field("providerID"))
            }
            Err(W::ProviderNotFound(id)) => Err(ApiError::invalid_request(format!(
                "Web search provider not found: {id}"
            ))
            .with_kind("websearch_provider_not_found")
            .with_field("providerID")),
            Err(W::Disabled) => {
                Err(ApiError::invalid_request("Web search is disabled")
                    .with_kind("websearch_disabled"))
            }
            Err(W::Request { provider_id, .. }) => Err(ApiError::service_unavailable(
                format!("Web search request failed: {provider_id}"),
                Some(provider_id),
            )),
        }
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
        _req: ExperimentalFlagGetRequest,
    ) -> Result<indexmap::IndexMap<String, bool>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let flags = oc_config::flag::resolve(
            &loc.location.entries,
            oc_util::version::CHANNEL,
            std::env::var("OPENCODE_FLAGS").ok().as_deref(),
        );
        let mut result = indexmap::IndexMap::new();
        if let Some(flag) = flags.get("full_codemode") {
            result.insert("full_codemode".to_string(), flag.enabled);
        }
        Ok(result)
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
        _req: ConfigShellsRequest,
    ) -> Result<Vec<ConfigShellOption>, ApiError> {
        self.locations.get(&ctx.location.directory).await?;
        let bin = self.app.global.bin.clone();
        let items = tokio::task::spawn_blocking(move || crate::shells::list(&bin))
            .await
            .map_err(defect)?;
        items.into_iter().map(from_json).collect()
    }

    async fn experimental_config_update(
        &self,
        ctx: &RequestContext,
        req: ExperimentalConfigUpdateRequest,
    ) -> Result<(), ApiError> {
        self.locations.get(&ctx.location.directory).await?;
        let dir = self.app.global.config.clone();
        let shell = req.body.shell;
        tokio::task::spawn_blocking(move || oc_config::load::update_shell(&dir, shell.as_deref()))
            .await
            .map_err(defect)?
            .map_err(defect)?;
        // Reload every loaded location; core announces `config.updated` (which drops our cached
        // services) when its configuration changed.
        for key in self.locations.keys() {
            match &self.runner {
                Some(r) => {
                    if let Err(e) = r.reload_location(&key).await {
                        tracing::warn!(location = key, error = %e, "configuration reload failed");
                    }
                }
                None => self.locations.forget(&key),
            }
        }
        Ok(())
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
        use oc_core::machine::{MachineError, MachinesError, UpdateState};

        self.require_machines(ctx).await?;
        let mode = req.body.mode.map(|mode| match mode {
            MachineUpdateMode::Drain => oc_core::machine::UpdateMode::Drain,
            MachineUpdateMode::Force => oc_core::machine::UpdateMode::Force,
        });
        let machine = req.name.clone();
        let result = self
            .app
            .machines
            .update(&machine, req.body.version.clone(), mode)
            .await
            .map_err(|e| match e {
                MachinesError::NotFound { machine, .. } => crate::machine_files::machine_not_found(
                    &machine,
                    format!("No machine named {machine:?}."),
                ),
                MachinesError::Machine(e) => match e {
                    MachineError::InvalidVersion { version } => ApiError::invalid_request(format!(
                        "{version} is not a worker version. Use major.minor.patch, such as {}.",
                        oc_core::machine::WORKER_VERSION
                    ))
                    .with_kind("invalid_version")
                    .with_field("version"),
                    MachineError::NotSent { .. } => ApiError::service_unavailable(
                        format!(
                            "{machine} is offline; its worker updates once it reconnects and is asked again."
                        ),
                        Some(machine.clone()),
                    ),
                    MachineError::Unknown { .. } => ApiError::service_unavailable(
                        format!(
                            "Lost connection to {machine}; the update may or may not have started."
                        ),
                        Some(machine.clone()),
                    ),
                    MachineError::UpdateTimeout { .. } => ApiError::service_unavailable(
                        format!(
                            "{machine}'s worker did not answer the update within {} seconds.",
                            oc_core::machine::UPDATE_DEADLINE.as_secs()
                        ),
                        Some(machine.clone()),
                    ),
                    MachineError::UpdateFailed {
                        reason, detail, ..
                    } => ApiError::conflict(
                        format!(
                            "{machine}'s worker did not update: {}",
                            detail.unwrap_or(reason)
                        ),
                        Some(machine.clone()),
                    ),
                    other => ApiError::defect(other.to_string()),
                },
                other => ApiError::defect(other.to_string()),
            })?;
        Ok(MachineUpdateResult {
            machine,
            version: result.version,
            state: match result.state {
                UpdateState::Downloading => MachineUpdateState::Downloading,
                UpdateState::Draining => MachineUpdateState::Draining,
                UpdateState::Restarting => MachineUpdateState::Restarting,
                UpdateState::UpToDate => MachineUpdateState::UpToDate,
            },
            running_processes: result.running_processes.map(i64::from),
            active_forwards: result.active_forwards.map(i64::from),
        })
    }

    // ---- experimental.machine.file -----------------------------------------------------------

    async fn experimental_machine_file_ticket(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMachineFileTicketRequest,
    ) -> Result<MachineFileTicket, ApiError> {
        // Upstream `parse` gates on machines being enabled before validating the path.
        self.require_machines(ctx).await?;
        crate::machine_files::split(&req.path)
            .ok_or_else(|| crate::machine_files::not_a_machine_path(&req.path))?;
        let Some(ticket) = ctx.auth.issue_file_ticket(&req.path) else {
            return Ok(MachineFileTicket {
                url: machine_file_url(&req.path, None),
                expires: None,
            });
        };
        Ok(MachineFileTicket {
            url: machine_file_url(&req.path, Some(&ticket.ticket)),
            expires: Some(ticket.expires as i64),
        })
    }

    async fn experimental_machine_file_read(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMachineFileReadRequest,
    ) -> Result<oc_server::MachineFile, ApiError> {
        if ctx.auth.required() {
            if let Some(ticket) = req.ticket.as_deref() {
                if !ctx.auth.verify_file_ticket(ticket, &req.path) {
                    return Err(ApiError::unauthorized(
                        "File ticket is invalid, expired or for another path",
                    ));
                }
            } else if !ctx.auth.authorized_request(&ctx.query, &ctx.headers) {
                return Err(ApiError::unauthorized("Authentication required"));
            }
        }
        // Upstream `parse` (via `locate`) gates on machines enabled before path validation.
        self.require_machines(ctx).await?;
        let located =
            crate::machine_files::locate(&self.app.machines, &self.app.workspaces, &req.path)
                .await?;
        let probe = located
            .driver
            .read(
                &located.absolute,
                Some(oc_core::environment::ReadRange {
                    offset: 0,
                    length: 1,
                }),
            )
            .await
            .map_err(|e| crate::machine_files::env_error(&located, &req.path, "File", e))?;
        let (info, bytes) = located
            .driver
            .read(&located.absolute, None)
            .await
            .map_err(|e| crate::machine_files::env_error(&located, &req.path, "File", e))?;
        if info.size != probe.0.size || info.mtime_ms != probe.0.mtime_ms {
            return Err(ApiError::defect(format!(
                "{} changed while it was read",
                req.path
            )));
        }
        let name = crate::machine_files::basename(&located.absolute);
        let mime = mime_guess::from_path(&name)
            .first_or_octet_stream()
            .to_string();
        Ok(oc_server::MachineFile {
            name,
            mime,
            bytes: bytes.into(),
            mtime_ms: (probe.0.mtime_ms > 0.0).then_some(probe.0.mtime_ms as i64),
        })
    }

    async fn experimental_machine_file_list(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMachineFileListRequest,
    ) -> Result<Vec<MachineFileEntry>, ApiError> {
        self.require_machines(ctx).await?;
        let located =
            crate::machine_files::locate(&self.app.machines, &self.app.workspaces, &req.path)
                .await?;
        let entries =
            located.driver.list(&located.absolute).await.map_err(|e| {
                crate::machine_files::env_error(&located, &req.path, "Directory", e)
            })?;
        let mut items: Vec<MachineFileEntry> = Vec::new();
        for entry in &entries {
            let Some(kind) = crate::machine_files::resolve_entry(&located, entry).await else {
                continue;
            };
            if !matches!(
                kind,
                oc_core::environment::FileType::File | oc_core::environment::FileType::Directory
            ) {
                continue;
            }
            let path = crate::machine_files::join(&located.absolute, &entry.name, located.windows);
            items.push(MachineFileEntry {
                path: crate::machine_files::resource(&located.environment, &path, located.windows),
                r#type: if kind == oc_core::environment::FileType::Directory {
                    MachineFileEntryType::Directory
                } else {
                    MachineFileEntryType::File
                },
            });
        }
        items.sort_by(|a, b| {
            let a_dir = a.r#type == MachineFileEntryType::Directory;
            let b_dir = b.r#type == MachineFileEntryType::Directory;
            b_dir.cmp(&a_dir).then_with(|| a.path.cmp(&b.path))
        });
        Ok(items)
    }
}

fn machine_file_url(path: &str, ticket: Option<&str>) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("path", path);
    if let Some(ticket) = ticket {
        query.append_pair("ticket", ticket);
    }
    format!("/api/experimental/machine/file/read?{}", query.finish())
}

/// An MCP server's OAuth login (`metadata.source == "mcp"`).
fn is_mcp_integration(info: &oc_ai::credentials::integration::IntegrationInfo) -> bool {
    info.metadata
        .as_ref()
        .and_then(|m| m.get("source"))
        .and_then(Value::as_str)
        == Some("mcp")
}

/// Credential listings mark each integration's last credential (in list order) active.
fn credential_entries(items: &[oc_ai::credentials::Credential]) -> Vec<Value> {
    let mut selected = std::collections::HashMap::new();
    for item in items {
        selected.insert(item.integration_id.clone(), item.id.clone());
    }
    items
        .iter()
        .map(|i| {
            json!({
                "id": i.id, "integrationID": i.integration_id, "label": i.label,
                "active": selected.get(&i.integration_id) == Some(&i.id), "value": i.value,
            })
        })
        .collect()
}

fn integration_error(e: oc_ai::credentials::integration::IntegrationError) -> ApiError {
    ApiError::defect(e.to_string())
}

/// `Integration.AuthorizationError` → 400 `integration_authorization`.
fn authorization_error(e: oc_ai::credentials::integration::IntegrationError) -> ApiError {
    use oc_ai::credentials::integration::IntegrationError as E;
    match e {
        E::Authorization(m) if !m.trim().is_empty() => {
            ApiError::invalid_request(m).with_kind("integration_authorization")
        }
        E::Defect(m) => ApiError::defect(m),
        _ => ApiError::invalid_request("Authentication failed")
            .with_kind("integration_authorization"),
    }
}

/// `PersistentPty.UnavailableError` → 503 `{service:"opencode-pty"}`; `NotFoundError` → 404.
fn persistent_error(e: oc_persistent_pty::Error) -> ApiError {
    match e {
        oc_persistent_pty::Error::Unavailable(m) => {
            ApiError::service_unavailable(m, Some("opencode-pty".into()))
        }
        oc_persistent_pty::Error::NotFound(id) => ApiError::pty_not_found(id),
        oc_persistent_pty::Error::InvalidCwd { message, .. } => ApiError::invalid_request(message)
            .with_kind("invalid_cwd")
            .with_field("cwd"),
    }
}

/// `Worktree.Error` → 404 ProjectNotFoundError or 400 `WorktreeError{name, data}`.
fn worktree_error(e: oc_core::worktree::WorktreeError) -> ApiError {
    use oc_core::worktree::WorktreeError as W;
    match e {
        W::ProjectNotFound(id) => ApiError::project_not_found(id),
        W::SourceDirectoryNotFound(d) => ApiError::worktree(
            format!(
                "Cannot create a worktree from {d}: it is not a checkout of this project that supports worktrees, such as a git repository"
            ),
            None,
        ),
        W::DestinationExists(d) => {
            ApiError::worktree(format!("Worktree destination already exists: {d}"), None)
        }
        W::InvalidDirectory(d) => {
            ApiError::worktree(format!("Invalid worktree directory: {d}"), None)
        }
        W::Git {
            message,
            force_required,
        } => ApiError::worktree(message, force_required),
        other => ApiError::worktree(other.to_string(), None),
    }
}

/// Input side of a location PTY attachment.
struct PtyHandle(Arc<oc_core::pty::Attachment>);

impl oc_server::PtyControl for PtyHandle {
    fn write(&self, data: &str) {
        self.0.write(data);
    }
    fn detach(&self) {
        self.0.detach();
    }
}

fn pty_error(e: oc_core::pty::PtyError) -> ApiError {
    match e {
        oc_core::pty::PtyError::NotFound(id) | oc_core::pty::PtyError::Exited(id) => {
            ApiError::pty_not_found(id)
        }
        oc_core::pty::PtyError::Spawn(m) => ApiError::defect(m),
    }
}

fn mcp_not_found(server: &str) -> ApiError {
    ApiError::mcp_server_not_found(server, format!("MCP server not found: {server}"))
}

fn mcp_error(server: &str, e: oc_mcp::ManagerError) -> ApiError {
    match e {
        oc_mcp::ManagerError::NotFound(_) => mcp_not_found(server),
        other => ApiError::defect(other.to_string()),
    }
}

/// `Form.*` errors with upstream tags/messages.
fn form_error(e: FormError) -> ApiError {
    match e {
        FormError::NotFound(id) => ApiError::form_not_found(id),
        FormError::AlreadySettled(id) => {
            let message = format!("Form already settled: {id}");
            ApiError::form_already_settled(id, message)
        }
        FormError::InvalidAnswer { id, message } => ApiError::form_invalid_answer(id, message),
        FormError::AlreadyExists(id) => {
            ApiError::conflict(format!("Form already exists: {id}"), Some(id))
        }
        FormError::InvalidForm(m) => ApiError::invalid_request(m).with_field("fields"),
    }
}

fn attempt_not_found(integration: &str, attempt: &str, kind: &str) -> ApiError {
    ApiError::integration_attempt_not_found(
        integration,
        attempt,
        format!("{kind} attempt not found: {attempt}"),
    )
}

impl Engine {
    /// `credential.create` at the global config location.
    async fn credential_create_at(
        &self,
        loc: &crate::locations::Loc,
        req: CredentialCreateRequest,
    ) -> Result<CredentialEntry, ApiError> {
        let integrations = self.models().integrations_for(Some(&loc.key));
        self.require_connectable(&loc.key, &integrations, &req.body.integration_id)
            .await?;
        let b = req.body;
        let store = self.credentials();
        if let Some(id) = &b.id
            && store.get(id).await.map_err(defect)?.is_some()
        {
            return Err(ApiError::conflict(
                format!("Credential already exists: {id}"),
                Some(id.clone()),
            ));
        }
        let input = oc_ai::credentials::CreateCredential {
            id: b.id,
            integration_id: b.integration_id,
            value: conv(b.value)?,
            label: b.label,
            activate: b.activate,
        };
        let created = store.create(input).await.map_err(defect)?;
        let items = store.list(&created.integration_id).await.map_err(defect)?;
        let entry = credential_entries(&items).into_iter().find(|e| e["id"] == json!(created.id)).unwrap_or_else(|| {
            json!({"id": created.id, "integrationID": created.integration_id, "label": created.label, "active": false, "value": created.value})
        });
        from_json(entry)
    }

    /// Shell commands are per location upstream: one created elsewhere is not found here.
    async fn owned_shell(&self, ctx: &RequestContext, id: &str) -> Result<(), ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let directory = loc.location.directory.to_string_lossy().into_owned();
        self.shell()
            .recover(
                &directory,
                ctx.location.workspace_id.as_deref(),
                loc.project_id(),
            )
            .await;
        let Ok(info) = self.shell().get(id) else {
            return Err(ApiError::shell_not_found(id));
        };
        let owner = self.shell_owner.lock().get(id).cloned();
        // A command taken back from the daemon belongs to the location it was started in.
        let recovered = self
            .shell()
            .location_of(id)
            .filter(|l| l.directory == directory)
            .map(|_| loc.key.clone());
        let owner = match owner.or(recovered) {
            Some(owner) => Some(owner),
            // A background shell the shell tool started belongs to its session's location (upstream's
            // location-scoped Shell service), so `run` can remove it when it cancels.
            None => match info.metadata.get("sessionID").and_then(Value::as_str) {
                Some(session) => self
                    .session_scope(session)
                    .await
                    .ok()
                    .map(|(_, l)| l.key.clone()),
                None => None,
            },
        };
        if owner.as_ref() != Some(&loc.key) {
            return Err(ApiError::shell_not_found(id));
        }
        Ok(())
    }

    /// `config.worktree.directory` of the project's canonical location.
    async fn worktree_parent(&self, project_id: &str) -> Option<String> {
        let project = oc_core::project::get(&self.app.bus, project_id)
            .ok()
            .flatten()?;
        let canonical = project.get("canonical")?.as_str()?.to_string();
        let loc = self.locations.get(&canonical).await.ok()?;
        oc_config::fold::worktree_directory(
            &loc.location.entries,
            &self.app.global.home,
            std::path::Path::new(&canonical),
        )
        .map(|p| p.display().to_string())
    }

    /// The location's VCS service: the provider its registry selects (plugin `vcs` transforms
    /// included) over the location's scope.
    async fn vcs(&self, ctx: &RequestContext) -> Result<oc_core::vcs::Vcs, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let registry = self.app.plugins.vcs(&loc.key, loc.vcs()).await;
        Ok(oc_core::vcs::Vcs {
            provider: registry.selected(loc.vcs()),
            scope: oc_core::vcs::Scope::of(&loc.location),
        })
    }

    /// The worktree strategies of a project's canonical checkout location (booted first, like
    /// upstream's `Worktree.load`).
    async fn worktree_strategies(&self, project_id: &str) -> oc_core::worktree::Strategies {
        if let Some(dir) = oc_core::worktree::project_worktree(&self.app.bus, project_id)
            && std::path::Path::new(&dir).is_dir()
        {
            let _ = self.locations.get(&dir).await;
        }
        oc_core::worktree::strategies(&self.app.plugins, &self.app.bus, project_id).await
    }

    /// `model.list` with `?types=`: enabled models of the given types, chat when none are given
    /// (`Model.available(types)`). Unknown types list nothing.
    pub async fn model_list_of(
        &self,
        ctx: &RequestContext,
        types: &[String],
    ) -> Result<Vec<ModelInfo>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        let catalog = self.catalog(&loc).await?;
        catalog
            .available_models_of(types)
            .into_iter()
            .map(conv)
            .collect()
    }

    /// `usage.limits` (`GET /api/experimental/usage/limits`): the usage limits of the OpenCode Console workspace
    /// the location is signed in to, `None` (`data: null`) when it is not; a Console that can't answer gives 503
    /// `{service: "opencode"}`.
    pub async fn usage_limits(&self, ctx: &RequestContext) -> Result<Option<Value>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        self.catalog(&loc).await?;
        let integrations = self.models().integrations_for(Some(&loc.key));
        let user_agent = format!(
            "opencode/{}/{}/{}",
            oc_util::version::CHANNEL,
            self.app.version,
            oc_util::version::ARTIFACT
        );
        oc_core::usage_limits::get(
            &integrations,
            &oc_core::usage_limits::ReqwestHttp::default(),
            &user_agent,
        )
        .await
        .map_err(|e| ApiError::service_unavailable(e.message, Some("opencode".into())))
    }

    /// The location's web search service with its config `websearch` selection applied
    /// (`false` disables, a provider id pins; the config plugin runs after plugin transforms).
    pub(crate) fn configure_websearch(
        &self,
        loc: &crate::locations::Loc,
    ) -> Arc<oc_tools::websearch::WebSearch> {
        let websearch = self
            .app
            .plugins
            .websearch_for(&loc.key)
            .unwrap_or_else(|| self.websearch.clone());
        if let Some(selection) = oc_core::plugins::config_websearch_selection(&loc.location.entries)
        {
            websearch.set_config_selection(Some(selection));
        }
        websearch
    }

    /// PTYs are per location upstream: a PTY created elsewhere is not found here.
    async fn owned_pty(&self, ctx: &RequestContext, id: &str) -> Result<(), ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        if self.pty_owner.lock().get(id) != Some(&loc.key) || self.app.ptys.get(id).is_err() {
            return Err(ApiError::pty_not_found(id));
        }
        Ok(())
    }

    async fn mcp_for(
        &self,
        ctx: &RequestContext,
        server: &str,
    ) -> Result<Arc<oc_mcp::McpManager>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        self.mcp(&loc).await.ok_or_else(|| mcp_not_found(server))
    }

    /// `requireOwnedForm`: the form must exist and belong to the session.
    fn owned_form(&self, session_id: &str, form_id: &str) -> Result<Value, ApiError> {
        let form = self
            .app
            .forms
            .get(form_id)
            .map_err(|_| ApiError::form_not_found(form_id))?;
        if form.get("sessionID").and_then(Value::as_str) != Some(session_id) {
            return Err(ApiError::form_not_found(form_id));
        }
        Ok(form)
    }

    /// `ManagedPolicy.statements(config.entries())` of a location: every config statement, whether or not the
    /// `opencode.config.policy` plugin runs.
    async fn statements(
        &self,
        directory: &str,
    ) -> Result<Vec<oc_config::policy::Statement>, ApiError> {
        let loc = self.locations.get(directory).await?;
        Ok(oc_config::policy::statements(&loc.location.entries))
    }

    /// `requireConnectable`: `integration.connect` decides which integrations can be connected (MCP logins skip it).
    async fn require_connectable(
        &self,
        directory: &str,
        integrations: &oc_ai::credentials::Integrations,
        id: &str,
    ) -> Result<(), ApiError> {
        if integrations
            .get(id)
            .await
            .ok()
            .flatten()
            .is_some_and(|i| is_mcp_integration(&i))
        {
            return Ok(());
        }
        let statements = self.statements(directory).await?;
        match oc_config::policy::connect_denial(&statements, id) {
            Some(denied) => Err(ApiError::invalid_request(format!(
                "{}: connecting {id} is not allowed",
                denied.message
            ))
            .with_kind("integration_policy")),
            None => Ok(()),
        }
    }

    fn credentials(&self) -> &Arc<dyn oc_ai::credentials::CredentialStore> {
        self.models().integrations.store()
    }

    /// `Plugin.awaitActivation`: building the catalog registers integrations and their methods.
    /// Returns the location's integration registry (upstream `Integration` is location-scoped).
    async fn integrations_ready(
        &self,
        ctx: &RequestContext,
    ) -> Result<Arc<oc_ai::credentials::Integrations>, ApiError> {
        let loc = self.locations.get(&ctx.location.directory).await?;
        self.catalog(&loc).await?;
        let integrations = self.models().integrations_for(Some(&loc.key));
        // `WellKnownPlugin`: persisted sources contribute command login methods.
        match self.wellknown.entries().await {
            Ok(entries) => oc_ai::credentials::wellknown::register(&integrations, &entries),
            Err(e) => tracing::warn!(error = %e, "failed to load wellknown sources"),
        }
        // The MCP layer registers every remote server as an OAuth integration.
        if let Some(mcp) = self.mcp(&loc).await {
            oc_core::mcp::register_integrations(&integrations, &mcp);
        }
        Ok(integrations)
    }

    async fn integration(
        &self,
        integrations: &oc_ai::credentials::Integrations,
        id: &str,
    ) -> Result<oc_ai::credentials::integration::IntegrationInfo, ApiError> {
        match integrations.get(id).await.map_err(integration_error)? {
            Some(i) => Ok(i),
            None => Err(ApiError::integration_not_found(id)),
        }
    }

    /// `FormLocationMiddleware`: `global` selects the request location.
    async fn form_scope(
        &self,
        ctx: &RequestContext,
        session_id: &str,
    ) -> Result<Arc<crate::locations::Loc>, ApiError> {
        if session_id == "global" {
            return self.locations.get(&ctx.location.directory).await;
        }
        Ok(self.session_scope(session_id).await?.1)
    }
}

/// Package targets of an inventory (`plugin.check`/`plugin.update`), deduplicated in order.
fn package_targets(inventory: &[Value]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for plugin in inventory {
        if plugin.pointer("/source/type").and_then(Value::as_str) == Some("package")
            && let Some(t) = plugin.pointer("/source/target").and_then(Value::as_str)
            && !out.iter().any(|o| o == t)
        {
            out.push(t.to_string());
        }
    }
    out
}

/// `generateError` (server/src/handlers/generate.ts): `Generate.Error` as protocol errors.
fn generate_error(error: oc_core::generate::GenerateError) -> ApiError {
    use oc_core::generate::GenerateError as G;
    match error {
        G::ModelNotFound {
            provider_id,
            model_id,
            message,
        } => ApiError::model_not_found(provider_id, model_id, message),
        G::UnsupportedModel {
            provider_id,
            model_id,
            capability,
            message,
        } => ApiError::unsupported_model(provider_id, model_id, capability, message),
        G::InvalidRequest { message, field } => {
            let e = ApiError::invalid_request(message);
            match field {
                Some(f) => e.with_field(f),
                None => e,
            }
        }
        G::ProviderRequest {
            provider_id,
            reason,
            message,
            status,
            retry_after_ms,
        } => ApiError::provider_request(provider_id, reason, message, status, retry_after_ms),
        G::Unavailable { message, service } => ApiError::service_unavailable(message, service),
    }
}

impl Engine {
    /// The location of an artifact route after validation (`server/src/handlers/artifact.ts`
    /// `inLocation`): an explicit directory, else the session's, else the stored artifact's, else the
    /// request's; booted (2.2.7 no longer waits for its plugins).
    async fn artifact_location(
        &self,
        ctx: &RequestContext,
        session_id: Option<&str>,
        artifact_id: Option<&str>,
    ) -> Result<Arc<crate::locations::Loc>, ApiError> {
        let directory = if ctx.explicit_location {
            ctx.location.directory.clone()
        } else if let Some(session_id) = session_id {
            self.session(session_id)?.location.directory
        } else {
            artifact_id
                .and_then(|id| oc_core::artifact::locate(&self.app.db, id))
                .unwrap_or_else(|| ctx.location.directory.clone())
        };
        self.locations.get(&directory).await
    }
}

struct BrowserTunnelSessionImpl {
    browsers: Arc<oc_core::browser::Browsers>,
    binding: oc_core::browser::gateway::Binding,
}

/// `process.memoryUsage()` analog: rss from `getrusage` (macOS reports bytes,
/// Linux KiB); the JS-heap fields have no Rust equivalent and read 0.
fn process_memory_usage() -> DebugHeapDumpResponseMemory {
    #[cfg(unix)]
    let rss = unsafe {
        let mut ru = std::mem::zeroed::<libc::rusage>();
        if libc::getrusage(libc::RUSAGE_SELF, &mut ru) == 0 {
            #[cfg(target_os = "macos")]
            {
                ru.ru_maxrss as f64
            }
            #[cfg(not(target_os = "macos"))]
            {
                ru.ru_maxrss as f64 * 1024.0
            }
        } else {
            0.0
        }
    };
    #[cfg(not(unix))]
    let rss = 0.0;
    DebugHeapDumpResponseMemory {
        rss: JsNumber(rss),
        heap_total: JsNumber(0.0),
        heap_used: JsNumber(0.0),
        external: JsNumber(0.0),
        array_buffers: JsNumber(0.0),
    }
}

/// A minimal well-formed V8 heap snapshot document (one `<root>` node): opencode-rs has
/// no JavaScript heap graph to serialize, unlike upstream's `v8.writeHeapSnapshot`.
fn minimal_heap_snapshot() -> &'static str {
    r#"{"snapshot":{"meta":{"node_types":["string","object","object","object","object","object","object","object","object","object","object","object","object","object","object","object","object","object","object","object","object","object","object","object","object","object"],"node_fields":["type","name","id","self_size","edge_count","trace_node_id"],"edge_types":["context","element","property","internal","hidden","shortcut","weak"],"edge_fields":["type","name_or_index","to_node"],"trace_function_info_fields":[],"trace_node_fields":["id","function_info_index","count","size","children"]},"node_count":1,"edge_count":0,"trace_function_count":0},"nodes":[1,0,1,0,0,0],"edges":[],"trace_function_infos":[],"trace_nodes":[],"strings":["<root>"]}"#
}

impl Engine {
    async fn machines_enabled(&self, _ctx: &RequestContext) -> Result<bool, ApiError> {
        // Upstream reads the flag from the server's base configuration location
        // (`handlers/machine.ts` `baseConfigMachinesEnabled`: `Flag.enabled("machines")` provided
        // with the location at `global.config`), not from the request's location; a location that
        // cannot load leaves machines disabled. Resolving that location also persists its project,
        // as upstream's `Location.get` does.
        let directory = self.app.global.config.display().to_string();
        let Ok(loc) = self.locations.get(&directory).await else {
            return Ok(false);
        };
        Ok(oc_config::flag::resolve(
            &loc.location.entries,
            oc_util::version::CHANNEL,
            std::env::var("OPENCODE_FLAGS").ok().as_deref(),
        )
        .get("machines")
        .is_some_and(|flag| flag.enabled))
    }

    async fn require_machines(&self, ctx: &RequestContext) -> Result<(), ApiError> {
        if !self.machines_enabled(ctx).await? {
            return Err(ApiError::forbidden(crate::automations::MACHINES_DISABLED));
        }
        Ok(())
    }
}

fn map_machine_info(info: oc_core::machine::MachineInfo) -> MachineInfo {
    use oc_core::machine::{ConnectionKind, ConnectionPath};

    // 2.4.5 models the machine's state as one tagged union; this server keeps the same facts flat.
    let status = if !info.paired {
        MachineStatus::Unpaired(MachineStatusUnpaired {
            r#type: LitUnpaired,
        })
    } else if info.online {
        MachineStatus::Online(MachineStatusOnline {
            r#type: LitOnline,
            os: info.os.unwrap_or_default(),
            arch: info.arch.unwrap_or_default(),
            version: None,
            connection: info.connection.map(|c| match c.kind {
                ConnectionKind::Websocket => {
                    MachineTransport::Websocket(MachineTransportWebsocket {
                        r#type: LitWebsocket,
                    })
                }
                ConnectionKind::Iroh => MachineTransport::Iroh(MachineTransportIroh {
                    r#type: LitIroh,
                    // A route is a path and a round-trip time together; neither half stands alone.
                    route: c
                        .path
                        .zip(c.rtt)
                        .map(|(path, rtt)| MachineTransportIrohRoute {
                            path: match path {
                                ConnectionPath::Direct => MachineTransportIrohRoutePath::Direct,
                                ConnectionPath::Relayed => MachineTransportIrohRoutePath::Relayed,
                            },
                            rtt: rtt.into(),
                        }),
                }),
            }),
        })
    } else {
        MachineStatus::Offline(MachineStatusOffline { r#type: LitOffline })
    };
    MachineInfo {
        id: info.id,
        status,
    }
}

struct MachineLinkSessionImpl {
    machines: Arc<oc_core::machine::Machines>,
}

#[async_trait]
impl oc_server::MachineLinkSession for MachineLinkSessionImpl {
    async fn run(&self, socket: axum::extract::ws::WebSocket) {
        use axum::extract::ws::Message;
        use oc_core::machine::frames::{
            ConnectionInfo, ConnectionKind, ConnectionPath, MAX_ENCRYPTED_FRAME,
        };
        use oc_core::machine::link::FixedKeys;
        use oc_core::machine::worker_client::ChannelCarrier;

        let (mut sink, mut stream) = socket.split();
        let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        let (in_tx, in_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();

        let carrier = ChannelCarrier::new(
            out_tx,
            in_rx,
            Some(ConnectionInfo {
                kind: ConnectionKind::Websocket,
                path: Some(ConnectionPath::Direct),
                rtt: None,
            }),
        );

        let writer = tokio::spawn(async move {
            while let Some(bytes) = out_rx.recv().await {
                if sink.send(Message::Binary(bytes.into())).await.is_err() {
                    break;
                }
            }
            let _ = sink.close().await;
        });

        let reader = tokio::spawn(async move {
            while let Some(Ok(msg)) = stream.next().await {
                match msg {
                    Message::Binary(bytes) => {
                        if bytes.len() > MAX_ENCRYPTED_FRAME || in_tx.send(bytes.to_vec()).is_err()
                        {
                            break;
                        }
                    }
                    Message::Close(_) => break,
                    Message::Ping(_) | Message::Pong(_) => {}
                    Message::Text(_) => break,
                }
            }
        });

        let _ = self
            .machines
            .serve_carrier(carrier, FixedKeys::default())
            .await;

        writer.abort();
        reader.abort();
    }
}

#[async_trait]
impl oc_server::BrowserTunnelSession for BrowserTunnelSessionImpl {
    async fn run(&self, socket: axum::extract::ws::WebSocket) {
        let (sink, stream) = socket.split();
        let adapter = AxumBrowserSocket { sink, stream };
        let _ = self
            .browsers
            .serve_tunnel(self.binding.clone(), Box::new(adapter))
            .await;
    }
}

struct AxumBrowserSocket {
    sink: futures::stream::SplitSink<axum::extract::ws::WebSocket, axum::extract::ws::Message>,
    stream: futures::stream::SplitStream<axum::extract::ws::WebSocket>,
}

#[async_trait]
impl oc_core::browser::stream_mux::BinarySocket for AxumBrowserSocket {
    async fn recv(&mut self) -> Option<Result<Vec<u8>, String>> {
        use axum::extract::ws::Message;
        loop {
            match self.stream.next().await? {
                Ok(Message::Binary(bytes)) => return Some(Ok(bytes.to_vec())),
                Ok(Message::Close(_)) => return None,
                Ok(Message::Ping(_) | Message::Pong(_)) => continue,
                Ok(Message::Text(_)) => return Some(Err("text frames are not supported".into())),
                Err(error) => return Some(Err(error.to_string())),
            }
        }
    }

    async fn send(&mut self, frame: Vec<u8>) -> Result<(), String> {
        self.sink
            .send(axum::extract::ws::Message::Binary(frame.into()))
            .await
            .map_err(|error| error.to_string())
    }

    async fn close(&mut self, code: u16, reason: &str) {
        let frame = axum::extract::ws::CloseFrame {
            code,
            reason: reason.to_string().into(),
        };
        let _ = self
            .sink
            .send(axum::extract::ws::Message::Close(Some(frame)))
            .await;
    }
}

/// An `Artifact.*Error` as the routes report it (`mapCommon`).
fn artifact_error(error: oc_core::artifact::Error) -> ApiError {
    use oc_core::artifact::Error as E;
    let message = error.message();
    match error {
        E::Disabled => ApiError::forbidden(message),
        E::NotFound(id) => ApiError::artifact_not_found(id, message),
        E::ProviderNotFound(id) => ApiError::provider_not_found_message(id, message),
        E::Invalid { field, .. } => {
            let e = ApiError::invalid_request(message).with_kind("artifact_invalid");
            match field {
                Some(f) => e.with_field(f),
                None => e,
            }
        }
        E::Provider { provider_id, .. } => {
            ApiError::service_unavailable(message, Some(provider_id))
        }
        E::SessionNotFound(id) => ApiError::session_not_found(id),
        E::FileMissing { path, .. } => ApiError::file_not_found_message(path, message),
        E::Defect(m) => defect(m),
    }
}

#[cfg(test)]
mod artifact_tests {
    use super::*;

    // `handlers/artifact.ts` `mapCommon`: each typed artifact failure as the routes report it.
    #[test]
    fn artifact_error_maps_to_protocol_tags() {
        use oc_core::artifact::Error as E;
        let disabled = artifact_error(E::Disabled);
        assert_eq!(disabled.tag(), Some("ForbiddenError"));
        assert_eq!(disabled.status().as_u16(), 403);

        let missing = artifact_error(E::NotFound("art_1".into()));
        assert_eq!(missing.tag(), Some("ArtifactNotFoundError"));
        assert_eq!(missing.body()["artifactID"], "art_1");
        assert_eq!(missing.status().as_u16(), 404);

        let no_provider = artifact_error(E::ProviderNotFound("s3".into()));
        assert_eq!(no_provider.tag(), Some("ProviderNotFoundError"));
        assert_eq!(no_provider.body()["providerID"], "s3");
        assert_eq!(no_provider.status().as_u16(), 404);

        let invalid = artifact_error(E::Invalid {
            reason: "nope".into(),
            field: Some("provider"),
        });
        assert_eq!(invalid.tag(), Some("InvalidRequestError"));
        assert_eq!(invalid.body()["kind"], "artifact_invalid");
        assert_eq!(invalid.body()["field"], "provider");
        assert_eq!(invalid.status().as_u16(), 400);

        let provider = artifact_error(E::Provider {
            provider_id: "cloudflare".into(),
            message: Some("down".into()),
        });
        assert_eq!(provider.tag(), Some("ServiceUnavailableError"));
        assert_eq!(provider.body()["service"], "cloudflare");
        assert_eq!(provider.status().as_u16(), 503);

        let session = artifact_error(E::SessionNotFound("ses_1".into()));
        assert_eq!(session.tag(), Some("SessionNotFoundError"));

        let file = artifact_error(E::FileMissing {
            artifact_id: "art_1".into(),
            path: "missing.js".into(),
        });
        assert_eq!(file.tag(), Some("FileNotFoundError"));
        assert_eq!(file.body()["path"], "missing.js");

        assert!(matches!(
            artifact_error(E::Defect("boom".into())),
            ApiError::Defect(_)
        ));
    }

    // The providers op encodes through the generated `ArtifactProvider` type: audiences and
    // defaultAudience are required there, so the core payload must carry them (op-1 fix).
    #[test]
    fn artifact_providers_payload_decodes_into_generated_provider() {
        let payload = json!({
            "id": "local",
            "name": "Local",
            "capabilities": ["static"],
            "audiences": ["local"],
            "defaultAudience": "local",
            "default": true
        });
        let decoded: ArtifactProvider = from_json(payload.clone()).unwrap();
        assert_eq!(decoded.default_audience, ArtifactVisibility::Local);
        assert_eq!(decoded.audiences, vec![ArtifactVisibility::Local]);
        // The pre-fix payload (no audiences) no longer has to decode — it must fail loudly
        // instead of silently dropping the fields.
        let legacy = json!({
            "id": "local",
            "name": "Local",
            "capabilities": ["static"],
            "default": true
        });
        assert!(from_json::<ArtifactProvider>(legacy).is_err());
    }

    // The get op encodes `Artifact.Content`: omitted and source ride along (op-4 fix).
    #[test]
    fn artifact_content_payload_decodes_with_omitted_and_source() {
        let payload = json!({
            "info": {
                "id": "art_1",
                "provider": "local",
                "title": "Report",
                "entry": "index.html",
                "url": "/api/experimental/artifacts/art_1/view/",
                "visibility": "local",
                "time": { "created": 100, "updated": 200 }
            },
            "files": { "index.html": "<h1>v1</h1>" },
            "omitted": { "data.json": 66560 },
            "source": "snapshot"
        });
        let decoded: ArtifactContent = from_json(payload).unwrap();
        assert_eq!(decoded.info.visibility, Some(ArtifactVisibility::Local));
        assert_eq!(decoded.source, ArtifactContentSource::Snapshot);
        assert_eq!(decoded.omitted.get("data.json"), Some(&66560.0));
    }

    // Create requests carry visibility through to the core input (backend wiring).
    #[test]
    fn artifact_create_input_carries_visibility() {
        let payload = json!({
            "title": "Shared",
            "files": { "index.html": "<p>x</p>" },
            "provider": "s3",
            "visibility": "public"
        });
        let decoded: ArtifactCreateInput = from_json(payload).unwrap();
        assert_eq!(decoded.visibility, Some(ArtifactVisibility::Public));
        assert_eq!(decoded.provider.as_deref(), Some("s3"));
    }
}
