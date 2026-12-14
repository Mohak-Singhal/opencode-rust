//! Recovery of image, video and Code Mode background jobs pending at the restart.

use std::sync::Arc;

use serde_json::json;

use oc_tools::host::{JobRecovery, JobStatus};

use super::Background;
use crate::runner::Engine;

impl Engine {
    /// `recoverImage`: an image job pending at the restart becomes its `<background-result kind="image">` notice.
    pub(super) async fn recover_image(&self, bg: &Background) {
        let JobRecovery::Image {
            session_id,
            path,
            model,
        } = &bg.recovery
        else {
            return;
        };
        let body = match bg.status {
            JobStatus::Running => {
                format!("Image request for {path} was cancelled because the server restarted.")
            }
            JobStatus::Completed => bg.output.clone().unwrap_or_else(|| {
                format!("Image request finished. Saved image: {path} ({model}).")
            }),
            JobStatus::Error => bg
                .error
                .clone()
                .unwrap_or_else(|| format!("Image request failed for {path}.")),
            _ => format!("Image request for {path} was cancelled."),
        };
        let state = if bg.status == JobStatus::Running {
            "cancelled"
        } else {
            bg.status.as_str()
        };
        let text = oc_tools::tools::image_generate::notice(&bg.id, state, &body);
        let metadata =
            json!({ "source": "generate_image", "jobID": bg.id, "state": state, "path": path });
        let _ = self
            .app
            .sessions
            .synthetic(
                session_id,
                Some(bg.notification_id.clone()),
                text,
                Some("Image generation".into()),
                metadata.as_object().cloned(),
                None,
            )
            .await;
        self.app.jobs.complete_background(&bg.notification_id);
    }

    /// `recoverVideoJob`: if the session/location still exists while running, keep awaiting the video
    /// generation; otherwise emit the final `<background-result kind="video">` notice.
    pub(super) async fn recover_video(self: &Arc<Self>, bg: &Background) {
        let JobRecovery::Video {
            session_id,
            path,
            video_id,
        } = &bg.recovery
        else {
            return;
        };
        if bg.status == JobStatus::Running
            && let Ok(session) = self.app.sessions.get(session_id)
            && self.location(&session.location.directory).await.is_ok()
        {
            let engine = self.clone();
            let blobs_dir = self.app.global.data.join("blobs");
            let vid = video_id.clone();
            let dest = std::path::PathBuf::from(path);
            let path_fail = path.clone();
            let nid = bg.notification_id.clone();
            let sid = session_id.clone();
            let job_id = bg.id.clone();
            let job_path = path.clone();
            let recovery = bg.recovery.clone();
            let engine_wait = engine.clone();
            let info = self.app.jobs.start_with(
                job_id.clone(),
                oc_tools::tools::video_generate::NAME.into(),
                Some(path.clone()),
                Some(sid.clone()),
                Some(recovery),
                Box::pin(async move {
                    let waited = engine
                        .generate_video_wait(&vid)
                        .await
                        .map_err(|e| format!("Video request failed for {path_fail}: {e}"))?;
                    oc_tools::tools::video_generate::copy_blobs(&blobs_dir, &waited, &dest)
                        .await
                        .map_err(|e| format!("Video request failed for {path_fail}: {e}"))
                }),
            );
            let _ = self.app.jobs.background(&info.id);
            let _ = nid;
            let app = self.app.clone();
            tokio::spawn(async move {
                let Some(settled) = app.jobs.wait(&job_id).await else {
                    return;
                };
                if settled.status == JobStatus::Cancelled {
                    let _ = engine_wait.generate_video_cancel(&job_id).await;
                }
                let state = settled.status.as_str();
                let body = match settled.status {
                    JobStatus::Completed => settled.output.unwrap_or_default(),
                    JobStatus::Error => settled
                        .error
                        .unwrap_or_else(|| format!("Video request failed for {job_path}.")),
                    _ => format!("Video request for {job_path} was cancelled."),
                };
                let text = oc_tools::tools::video_generate::notice(&job_id, state, &body);
                let metadata = json!({
                    "source": oc_tools::tools::video_generate::NAME,
                    "jobID": job_id,
                    "state": state,
                    "path": job_path,
                });
                let _ = app
                    .sessions
                    .synthetic(
                        &sid,
                        settled.notification_id.clone(),
                        text,
                        Some("Video generation".into()),
                        metadata.as_object().cloned(),
                        None,
                    )
                    .await;
                if let Some(n) = &settled.notification_id {
                    app.jobs.complete_background(n);
                }
            });
            return;
        }
        let body = match bg.status {
            JobStatus::Running => format!(
                "Video request for {path} couldn't be saved after the server restarted: its project folder no longer exists."
            ),
            JobStatus::Completed => bg
                .output
                .clone()
                .unwrap_or_else(|| format!("Video request finished. Saved video: {path}.")),
            JobStatus::Error => bg
                .error
                .clone()
                .unwrap_or_else(|| format!("Video request failed for {path}.")),
            _ => format!("Video request for {path} was cancelled."),
        };
        let state = if bg.status == JobStatus::Running {
            "error"
        } else {
            bg.status.as_str()
        };
        let text = oc_tools::tools::video_generate::notice(&bg.id, state, &body);
        let metadata = json!({
            "source": oc_tools::tools::video_generate::NAME,
            "jobID": bg.id,
            "state": state,
            "path": path,
        });
        let _ = self
            .app
            .sessions
            .synthetic(
                session_id,
                Some(bg.notification_id.clone()),
                text,
                Some("Video generation".into()),
                metadata.as_object().cloned(),
                None,
            )
            .await;
        self.app.jobs.complete_background(&bg.notification_id);
    }

    /// `recoverToolJob` for a Code Mode script (`CodeModeJob.notice`): one still running was interrupted by the
    /// restart; a settled one replays its result.
    pub(super) async fn recover_codemode(
        self: &Arc<Self>,
        bg: &Background,
        notices: &super::Notices,
    ) {
        let JobRecovery::Codemode { session_id, job_id } = &bg.recovery else {
            return;
        };
        let repl = self.app.sessions.repl.as_ref();
        let has_suspended = repl.is_some_and(|repl| repl.has_suspended_run(session_id, job_id));
        let suspended = repl
            .filter(|_| has_suspended)
            .and_then(|repl| repl.run_context(session_id, job_id));
        if let Some(context) = suspended {
            let resumed = self
                .resume_codemode_job(
                    session_id,
                    &context.message_id,
                    job_id.clone(),
                    bg.notification_id.clone(),
                    context.tool_call_id,
                    context.code,
                )
                .await;
            if resumed.is_ok() {
                // The replacement job reused the same notification ID, so its durable row now represents the live
                // continuation and must remain pending until that continuation settles.
                return;
            }
            tracing::warn!(job_id, error = ?resumed.err(), "failed to reattach suspended Code Mode job");
            if let Some(repl) = repl {
                let _ = repl.discard_suspended_run(session_id, job_id);
            }
        } else if has_suspended {
            tracing::warn!(
                job_id,
                "saved Code Mode continuation has no recoverable run context"
            );
            if let Some(repl) = repl {
                let _ = repl.discard_suspended_run(session_id, job_id);
            }
        }
        let (description, text, metadata) = crate::codemode::job::notice(
            &bg.id,
            bg.status,
            bg.output.as_deref(),
            bg.error.as_deref(),
        );
        // Restart notices must not revive idle owners of background tools — except a running Code Mode
        // script this boot could not resume: its owner has no execution left to report the interruption,
        // so the notice wakes an idle non-worker owner when full Code Mode is on (#68382).
        let resume = if bg.status != JobStatus::Running {
            false
        } else {
            match self.app.sessions.get(session_id) {
                Ok(session) if !is_worker_session(&session) => self
                    .location(&session.location.directory)
                    .await
                    .is_ok_and(|loc| crate::runner::full_codemode(&loc.entries)),
                _ => false,
            }
        };
        let admitted = self
            .app
            .sessions
            .synthetic(
                session_id,
                Some(bg.notification_id.clone()),
                text,
                Some(description),
                Some(metadata),
                None,
            )
            .await;
        if resume && admitted.is_ok() && !notices.suspended.lock().contains(session_id) {
            let mut wakes = notices.wakes.lock();
            if !wakes.iter().any(|id| id == session_id) {
                wakes.push(session_id.to_string());
            }
        }
        self.app.jobs.complete_background(&bg.notification_id);
    }
}

/// `CodeModeAgents.isWorkerSession`: a persisted worker marker (kind other than `agent`) on a child
/// session. At boot no worker is open, so the marker alone decides.
fn is_worker_session(session: &oc_schema::types::SessionInfo) -> bool {
    session.parent_id.is_some()
        && session
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.get(crate::codemode::agents::METADATA_KEY))
            .and_then(|marker| marker.get("kind"))
            .and_then(serde_json::Value::as_str)
            .is_some_and(|kind| kind != "agent")
}
