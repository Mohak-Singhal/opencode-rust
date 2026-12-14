//! Session endpoints whose logic lives here rather than in `crate::sessions`: listing, forking,
//! agent/model switches, shell runs, jobs, generation, the session log stream, views, export/import
//! and statistics.

use futures::StreamExt;
use oc_server::generated::{
    ExperimentalJobListRequest, ExperimentalSessionExportRequest, ExperimentalSessionImportRequest,
    ExperimentalSessionLogRequest, ExperimentalSessionStatsRequest, ExperimentalSessionStatsTools,
    ExperimentalSessionWaitRequest, JobInfo, JsonObject, SessionActiveRequest, SessionForkRequest,
    SessionGenerateRequest, SessionGenerateResponse, SessionGenerateResponseData, SessionInfo,
    SessionInterruptRequest, SessionInterruptResponse, SessionShellRequest, SessionStatsInfo,
    SessionSwitchAgentRequest, SessionSwitchModelRequest, SessionTransferData, SessionViewRequest,
    TokenUsageInfo, TokenUsageInfoCache,
};
use oc_server::{ApiError, RequestContext, SessionListRequest, SessionLogStream};
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::engine::Engine;
use crate::sessions::{active_map, session_error};
use crate::store;
use crate::util::{conv, defect, defect_chain, from_json};

impl Engine {
    pub(super) async fn session_list_inherent(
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

    pub(super) async fn session_active_inherent(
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

    pub(super) async fn session_fork_inherent(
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

    pub(super) async fn session_switch_agent_inherent(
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

    pub(super) async fn session_switch_model_inherent(
        &self,
        _ctx: &RequestContext,
        req: SessionSwitchModelRequest,
    ) -> Result<(), ApiError> {
        self.session(&req.session_id)?;
        let model = conv(req.body.model)?;
        oc_core::bus::without_location(|| self.app.sessions.switch_model(&req.session_id, model))
            .map_err(session_error)
    }

    pub(super) async fn session_shell_inherent(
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

    pub(super) async fn experimental_session_wait_inherent(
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
    pub(super) async fn experimental_job_list_inherent(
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

    pub(super) async fn session_generate_inherent(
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

    pub(super) async fn experimental_session_log_inherent(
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

    pub(super) async fn session_interrupt_inherent(
        &self,
        _ctx: &RequestContext,
        req: SessionInterruptRequest,
    ) -> Result<SessionInterruptResponse, ApiError> {
        let interrupted = self
            .interrupt(&req.session_id, req.resume.unwrap_or(false))
            .await?;
        Ok(SessionInterruptResponse { interrupted })
    }

    pub(super) async fn session_view_inherent(
        &self,
        _ctx: &RequestContext,
        req: SessionViewRequest,
    ) -> Result<(), ApiError> {
        self.app
            .sessions
            .view(&req.session_id, req.body.idle as u64)
            .map_err(session_error)
    }

    pub(super) async fn experimental_session_export_inherent(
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

    pub(super) async fn experimental_session_import_inherent(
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

    pub(super) async fn experimental_session_stats_inherent(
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
}
