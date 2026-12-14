//! Restart recovery (`core/session/execution/restart.ts`, 2.3.0): resume sessions whose execution claim survived a
//! process exit, and settle background jobs that were pending at that time. Shell and image outcomes are admitted
//! first, then subagent rows: a finished row replays its formatted report, a running child only counts its restart
//! attempt. Wakes from replayed reports wait until every suspended session counted its attempt; directly driven
//! children resume like root sessions; recovered subagent jobs start last.
//!
//! Shell commands that survived the restart in the process daemon are taken back: a running shell job is watched
//! again (`ShellTool.reattach`), and a foreground shell call the previous server left unsettled is settled as moved
//! to the background (`settleBackgroundedCalls`). A shell job whose command is gone is reported cancelled.

use std::collections::HashSet;
use std::sync::Arc;

use parking_lot::Mutex;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};

use oc_schema::event::SessionEvent;
use oc_schema::types::SessionError;
use oc_tools::host::{JobRecovery, JobStatus};

use crate::job::{SubagentNotice, parse_status};
use crate::runner::Engine;
use crate::session::SessionError as Admission;

mod media;
mod shell;
mod subagent;

pub const DEFAULT_MAX_ATTEMPTS: i64 = 10;
pub const RESTART_TEXT: &str = "The server restarted while you were working. Continue from where you left off without repeating completed work.";
const RESUME_EXHAUSTED: &str =
    "Execution was interrupted repeatedly and will not be resumed automatically.";

/// A persisted `job.background/*` record.
struct Background {
    id: String,
    notification_id: String,
    recovery: JobRecovery,
    status: JobStatus,
    output: Option<String>,
    error: Option<String>,
}

fn background(v: &Value) -> Option<Background> {
    Some(Background {
        id: v.get("id")?.as_str()?.to_string(),
        notification_id: v.get("notificationID")?.as_str()?.to_string(),
        recovery: serde_json::from_value(v.get("recovery")?.clone()).ok()?,
        status: parse_status(
            v.get("status")
                .and_then(Value::as_str)
                .unwrap_or("cancelled"),
        ),
        output: v.get("output").and_then(Value::as_str).map(str::to_string),
        error: v.get("error").and_then(Value::as_str).map(str::to_string),
    })
}

impl Engine {
    /// `SessionStore.listSuspended`: sessions with an unreleased claim, including directly driven children.
    fn list_suspended(&self) -> anyhow::Result<Vec<String>> {
        self.app.db.with(|c| {
            let mut s = c.prepare("SELECT id FROM session_v2 WHERE time_suspended IS NOT NULL")?;

            s.query_map([], |r| r.get(0))?.collect()
        })
    }

    /// `prepareResume`: count the attempt durably; terminalize past the budget, else admit the restart notice.
    async fn prepare_resume(&self, id: &str) -> anyhow::Result<bool> {
        let attempts: Option<i64> = self.app.db.with(|c| {
            c.query_row(
                "UPDATE session_v2 SET resume_attempts = resume_attempts + 1 WHERE id = ? RETURNING resume_attempts",
                [id],
                |r| r.get(0),
            )
            .optional()
        })?;
        let Some(attempts) = attempts else {
            return Ok(false);
        };
        if attempts > DEFAULT_MAX_ATTEMPTS {
            let session = id.to_string();
            self.app.bus.commit_with(
                vec![
                    SessionEvent::ExecutionFailed {
                        session_id: session.clone(),
                        error: SessionError::new("aborted", RESUME_EXHAUSTED),
                    }
                    .into(),
                ],
                |c, _, _| Ok(crate::session::Sessions::release(c, &session)?),
            )?;
            return Ok(false);
        }
        let meta = json!({"notice": "restart"}).as_object().cloned();
        // Upstream propagates a failed restart-notice publication. Do not start a resumed
        // execution without a durable continuation notice (restart.ts prepareResume).
        self.app
            .sessions
            .synthetic(
                id,
                None,
                RESTART_TEXT.into(),
                Some("Continuing after restart".into()),
                meta,
                None,
            )
            .await?;
        Ok(true)
    }

    /// `resumeSuspendedSessions` (called at managed server boot). Returns how many sessions it resumed.
    pub async fn resume_suspended(self: &Arc<Self>) -> anyhow::Result<usize> {
        let coordinator = self.app.coordinator();
        self.close_orphan_workers().await?;
        let active: HashSet<String> = coordinator.active().into_iter().collect();
        let pending: Vec<Background> = self
            .app
            .jobs
            .pending_background()
            .iter()
            .filter_map(background)
            .collect();
        let children: HashSet<String> = pending
            .iter()
            .filter_map(|b| match &b.recovery {
                JobRecovery::Subagent {
                    child_session_id, ..
                } if b.status == JobStatus::Running => Some(child_session_id.clone()),
                _ => None,
            })
            .collect();
        self.release_orphaned_child_claims()?;
        // A cancel persisted before its child could release the claim (a crash in between) leaves the claim behind.
        for bg in &pending {
            if let (
                JobStatus::Cancelled,
                JobRecovery::Subagent {
                    child_session_id, ..
                },
                None,
            ) = (bg.status, &bg.recovery, &bg.error)
                && !active.contains(child_session_id)
                && !children.contains(child_session_id)
            {
                self.app
                    .db
                    .with(|c| crate::session::Sessions::release(c, child_session_id))?;
            }
        }
        // Early notices wait for recovery's accounting, including sessions that exhaust their budget.
        let suspended: HashSet<String> = self
            .list_suspended()?
            .into_iter()
            .chain(children.iter().cloned())
            .filter(|s| !active.contains(s))
            .collect();
        // A row nothing ever delivered wakes its session now, but a suspended one counts its attempt first, so a
        // woken child cannot settle mid-sweep and wake its parent past that budget.
        let marked: HashSet<String> = self
            .app
            .db
            .with(crate::wake::pending_wakes)?
            .into_iter()
            .collect();
        let deferred: Vec<String> = marked.difference(&suspended).cloned().collect();
        let notices = Notices {
            suspended: Mutex::new(suspended),
            wakes: Mutex::new(deferred),
        };
        let result = self.sweep(&pending, &children, &notices).await;
        // Deferred wakes go out even when the sweep failed part way.
        let wakes = std::mem::take(&mut *notices.wakes.lock());
        for id in wakes {
            self.wake_owner(&id);
        }
        result
    }

    /// A worker handle is process-local. After a restart, any persisted worker marker whose session does not belong to
    /// this process is closed and its descendant work is stopped before ordinary recovery begins.
    async fn close_orphan_workers(&self) -> anyhow::Result<()> {
        let rows: Vec<(String, String)> = self.app.db.with(|c| {
            let mut statement =
                c.prepare("SELECT id, metadata FROM session_v2 WHERE metadata IS NOT NULL")?;
            statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect()
        })?;
        let mut workers = Vec::new();
        for (id, metadata) in rows {
            let Ok(metadata) = serde_json::from_str::<Value>(&metadata) else {
                continue;
            };
            let Some(marker) = metadata.get(crate::codemode::agents::METADATA_KEY) else {
                continue;
            };
            let own = marker.get("childID").and_then(Value::as_str) == Some(id.as_str());
            if own
                && marker.get("kind").and_then(Value::as_str) == Some("worker")
                && marker.get("closed").and_then(Value::as_bool) != Some(true)
                && !crate::codemode::agents::worker_is_open(&id)
            {
                workers.push(id);
            }
        }
        for root in workers {
            crate::codemode::agents::close_worker(&root);
            let mut pending = vec![root.clone()];
            let mut seen = HashSet::new();
            while let Some(session_id) = pending.pop() {
                if !seen.insert(session_id.clone()) {
                    continue;
                }
                let children: Vec<String> = self.app.db.with(|c| {
                    let mut statement =
                        c.prepare("SELECT id FROM session_v2 WHERE parent_id = ?1")?;
                    statement
                        .query_map([&session_id], |row| row.get(0))?
                        .collect()
                })?;
                pending.extend(children);
                self.app.jobs.cancel_session(&session_id);
                if self.app.coordinator().is_active(&session_id) {
                    self.app
                        .coordinator()
                        .interrupt(&session_id, Some(crate::coordinator::Reason::User), false)
                        .await;
                    self.app.coordinator().await_idle(&session_id).await;
                }
            }
            if let Ok(session) = self.app.sessions.get(&root) {
                let mut metadata = session.metadata.unwrap_or_default();
                let mut marker = metadata
                    .get(crate::codemode::agents::METADATA_KEY)
                    .cloned()
                    .unwrap_or(Value::Object(Default::default()));
                marker["closed"] = Value::Bool(true);
                metadata.insert(crate::codemode::agents::METADATA_KEY.into(), marker);
                self.app
                    .sessions
                    .set_metadata(&root, metadata)
                    .map_err(|error| anyhow::anyhow!(error.to_string()))?;
            }
        }
        Ok(())
    }

    async fn sweep(
        self: &Arc<Self>,
        pending: &[Background],
        children: &HashSet<String>,
        notices: &Notices,
    ) -> anyhow::Result<usize> {
        let coordinator = self.app.coordinator();
        let recoverable = |bg: &Background| {
            !self
                .app
                .jobs
                .get(&bg.id)
                .is_some_and(|j| j.status == JobStatus::Running)
        };
        // Shell and tool outcomes first, then calls a killed server left unsettled, and only then recovered children,
        // whose first resume would otherwise fail their own unsettled shell calls.
        let mut reattached = HashSet::new();
        for bg in pending
            .iter()
            .filter(|b| !matches!(b.recovery, JobRecovery::Subagent { .. }))
        {
            if !recoverable(bg) {
                continue;
            }
            match bg.recovery {
                JobRecovery::Shell { .. } => {
                    self.recover_shell_job(bg, notices, &mut reattached).await
                }
                JobRecovery::Image { .. } => self.recover_image(bg).await,
                JobRecovery::Video { .. } => self.recover_video(bg).await,
                JobRecovery::Codemode { .. } => self.recover_codemode(bg, notices).await,
                JobRecovery::Subagent { .. } => {}
            }
        }
        let suspended: Vec<String> = notices.suspended.lock().iter().cloned().collect();
        for session in suspended {
            if let Err(error) = self
                .settle_backgrounded_calls(&session, notices, &reattached)
                .await
            {
                tracing::warn!(sessionID = %session, error = %error, "failed to settle backgrounded shell calls");
            }
        }
        let mut resumable = Vec::new();
        for bg in pending
            .iter()
            .filter(|b| matches!(b.recovery, JobRecovery::Subagent { .. }))
        {
            if recoverable(bg) && self.recover_subagent(bg, notices).await? {
                resumable.push(bg);
            }
        }
        // A directly driven child can also settle and wake its parent. Count every claimed execution before starting
        // any of them, leaving running jobs to their subagent job.
        let resumed: HashSet<String> = coordinator.active().into_iter().collect();
        let mut direct = Vec::new();
        for id in self.list_suspended()? {
            if resumed.contains(&id) || children.contains(&id) {
                continue;
            }
            if self.prepare_resume(&id).await? {
                direct.push(id);
            }
        }
        let count = direct.len() + resumable.len();
        for id in direct {
            notices.suspended.lock().remove(&id);
            let c = coordinator.clone();
            tokio::spawn(async move {
                c.run(&id).await;
            });
        }
        // Start children only now: their reports wake parents, whose restart budget must already be charged.
        for bg in resumable {
            crate::job::start_subagent(
                &self.app,
                bg.recovery.clone(),
                Some(bg.notification_id.clone()),
            );
            if let JobRecovery::Subagent {
                child_session_id, ..
            } = &bg.recovery
            {
                notices.suspended.lock().remove(child_session_id);
            }
        }
        Ok(count)
    }

    /// `wake`: wake a session that still exists and has no staged revert.
    fn wake_owner(&self, id: &str) {
        if let Ok(s) = self.app.sessions.get(id)
            && s.revert.is_none()
        {
            self.app.coordinator().wake(id, crate::inbox::Scope::Input);
        }
    }

    /// `SessionStore.releaseOrphanedChildClaims`: release the claims of children whose parent was deleted.
    fn release_orphaned_child_claims(&self) -> anyhow::Result<()> {
        self.app.db.with(|c| {
            c.execute(
                "UPDATE session_v2 SET time_suspended = NULL, resume_attempts = 0 \
                 WHERE time_suspended IS NOT NULL AND parent_id NOT IN (SELECT id FROM session_v2)",
                [],
            )
        })?;
        Ok(())
    }
}

/// Restart notices admitted without waking; a wake is held until every suspended session counted its restart
/// attempt (`notices.synthetic` in `resumeSuspendedSessions`), and never sent to a session the sweep resumes.
struct Notices {
    suspended: Mutex<HashSet<String>>,
    wakes: Mutex<Vec<String>>,
}

impl Notices {
    async fn synthetic(
        &self,
        app: &crate::app::App,
        notice: SubagentNotice,
    ) -> Result<(), Admission> {
        let session = notice.session_id.clone();
        app.sessions
            .synthetic(
                &session,
                notice.id,
                notice.text,
                Some(notice.description),
                Some(notice.metadata),
                None,
            )
            .await?;
        if !self.suspended.lock().contains(&session) {
            let mut wakes = self.wakes.lock();
            if !wakes.contains(&session) {
                wakes.push(session);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
