//! Background jobs: listing, recovery, completion, generations, and subagent reports.

use std::collections::HashMap;

use oc_tools::host::{JobInfo, JobRecovery, JobStatus};
use serde_json::{Value, json};

use super::{Jobs, SubagentOutboxReport, SubagentReportState, now, owner_session, recovery_kind};
use crate::job::subagent::parse_status;

impl Jobs {
    /// `runningBackground`: recovery records of the backgrounded jobs still running (not settling a report or
    /// already acknowledged).
    pub fn running_background(&self) -> Vec<JobRecovery> {
        self.jobs
            .lock()
            .values()
            .filter(|j| {
                j.is_bg && j.info.status == JobStatus::Running && !j.settling && !j.consumed
            })
            .filter_map(|j| j.recovery.clone())
            .collect()
    }

    /// `pendingBackground`: the persisted records, oldest first (`time_created`, then `notification_id`), as
    /// `{id, notificationID, recovery, status, output?, error?}`.
    pub fn pending_background(&self) -> Vec<Value> {
        type Row = (
            String,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
        );
        let rows: Vec<Row> = self
            .db
            .with(|c| {
                let mut s = c.prepare(
                    "SELECT id, notification_id, recovery, status, output, error FROM job ORDER BY time_created ASC, notification_id ASC",
                )?;

                s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?.collect()
            })
            .unwrap_or_default();
        rows.into_iter()
            .filter_map(|(id, nid, recovery, status, output, error)| {
                let mut v = json!({
                    "id": id,
                    "notificationID": nid,
                    "recovery": serde_json::from_str::<Value>(&recovery).ok()?,
                    "status": status,
                });
                if let Some(o) = output {
                    v["output"] = json!(o);
                }
                if let Some(e) = error {
                    v["error"] = json!(e);
                }
                Some(v)
            })
            .collect()
    }

    /// `JobList.read` (`Job.backgroundJobs`): the persisted background jobs, oldest first, with the live job's
    /// status, completion time and title when it is the same generation, then the backgrounded live jobs not stored
    /// yet. Rows whose recovery does not decode are skipped.
    pub fn background_jobs(&self) -> Vec<ListedJob> {
        type Row = (String, String, String, Option<String>, String, i64, i64);
        let rows: Vec<Row> = self
            .db
            .with(|c| {
                let mut s = c.prepare(
                    "SELECT id, notification_id, status, title, recovery, time_created, time_updated FROM job \
                     ORDER BY time_created ASC, notification_id ASC",
                )?;

                s
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))?
                    .collect()
            })
            .unwrap_or_default();
        let jobs = self.jobs.lock();
        let mut seen = std::collections::HashSet::new();
        let mut items = Vec::new();
        for (id, notification_id, status, title, recovery, created, updated) in rows {
            let Some(recovery) = decode_recovery(&recovery) else {
                continue;
            };
            seen.insert(notification_id.clone());
            let live = jobs.get(&id).filter(|live| {
                live.info.notification_id.as_deref() == Some(notification_id.as_str())
            });
            let (status, completed, title) = match live {
                Some(live) => (
                    live.info.status,
                    live.info.completed_at,
                    live.info.title.clone().or(title),
                ),
                None => {
                    let status = parse_status(&status);
                    (
                        status,
                        (status != JobStatus::Running).then_some(updated as u64),
                        title,
                    )
                }
            };
            items.push(ListedJob {
                id,
                status,
                title,
                started: created as u64,
                completed,
                recovery,
            });
        }
        for live in jobs.values() {
            if live.consumed || live.settling {
                continue;
            }
            let Some(recovery) = live.recovery.clone().filter(|_| live.is_bg) else {
                continue;
            };
            if live
                .info
                .notification_id
                .as_ref()
                .is_some_and(|nid| seen.contains(nid))
            {
                continue;
            }
            items.push(ListedJob {
                id: live.info.id.clone(),
                status: live.info.status,
                title: live.info.title.clone(),
                started: live.info.started_at,
                completed: live.info.completed_at,
                recovery,
            });
        }
        items
    }

    /// `completeBackground`: delete the row once its notice is admitted. Still-running work keeps its entry, but must
    /// not write its row again when it settles.
    pub fn complete_background(&self, notification_id: &str) {
        self.complete_background_for(notification_id, None);
    }

    /// `wakeParent`: hand the restart doorbell to the parent's inbox row before the outbox goes, so a subagent that
    /// settles while the server is restarting still wakes its parent afterwards.
    pub fn complete_background_for(&self, notification_id: &str, wake_parent: Option<&str>) {
        if let Some(parent) = wake_parent
            && let Err(e) = self
                .db
                .with(|c| crate::wake::transfer_wake(c, notification_id, parent))
        {
            tracing::error!(
                error = %e,
                notificationID = notification_id,
                "failed to transfer the restart wake to the parent inbox"
            );
        }
        if let Err(e) = self.db.with(|c| {
            c.execute(
                "DELETE FROM job WHERE notification_id = ?",
                [notification_id],
            )
        }) {
            tracing::error!(error = %e, notificationID = notification_id, "failed to complete background job");
        }
        let mut jobs = self.jobs.lock();
        let key = jobs
            .iter()
            .find(|(_, j)| j.info.notification_id.as_deref() == Some(notification_id))
            .map(|(k, _)| k.clone());
        if let Some(k) = key {
            if jobs[&k].info.status == JobStatus::Running {
                jobs[&k].consumed = true;
            } else {
                jobs.shift_remove(&k);
            }
        }
    }

    /// `currentGeneration`: the job's generation, and whether it is running and not settling a report.
    pub fn current_generation(&self, id: &str) -> Option<(u64, bool)> {
        let jobs = self.jobs.lock();
        let job = jobs.get(id)?;
        Some((
            job.generation,
            job.info.status == JobStatus::Running && !job.settling,
        ))
    }

    /// `isCancelled`: whether an explicit caller cancellation stopped this job (not teardown).
    pub fn is_cancelled(&self, id: &str) -> bool {
        self.jobs
            .lock()
            .get(id)
            .is_some_and(|j| j.cancelled_by_caller)
    }

    /// [`Jobs::is_cancelled`] for one generation.
    pub fn is_cancelled_generation(&self, id: &str, generation: u64) -> bool {
        self.jobs
            .lock()
            .get(id)
            .is_some_and(|j| j.generation == generation && j.cancelled_by_caller)
    }

    /// `prepareSubagentReport`: claim the report of a backgrounded subagent job for the busy period that just settled.
    /// A generation reports at most once. A running generation starts settling; a cancelled one still belongs to this
    /// period when the bound generation matches (or none was bound, for a cancel in the creation tick).
    pub fn prepare_subagent_report(
        &self,
        id: &str,
        bound_generation: Option<u64>,
    ) -> SubagentReportState {
        let mut jobs = self.jobs.lock();
        let Some(job) = jobs.get_mut(id) else {
            return SubagentReportState::None;
        };
        let (Some(notification_id), Some(recovery @ JobRecovery::Subagent { .. })) =
            (&job.info.notification_id, &job.recovery)
        else {
            return SubagentReportState::None;
        };
        if !job.is_bg || job.reported {
            return SubagentReportState::None;
        }
        let live = job.info.status == JobStatus::Running && !job.settling;
        let cancelled = job.info.status == JobStatus::Cancelled
            && bound_generation.is_none_or(|g| g == job.generation);
        if !live && !cancelled {
            return SubagentReportState::None;
        }
        let state = SubagentReportState::Background {
            notification_id: notification_id.clone(),
            recovery: recovery.clone(),
            started_at: job.info.started_at,
        };
        job.reported = true;
        if job.info.status == JobStatus::Running {
            job.settling = true;
        }
        state
    }

    /// `recordSubagentReport`: upsert the formatted report on its notification ID. Runs inside the terminal event's
    /// commit, so it is pure SQL on that connection and never touches the live registry.
    pub fn record_subagent_report(
        c: &rusqlite::Connection,
        report: &SubagentOutboxReport,
    ) -> rusqlite::Result<()> {
        let JobRecovery::Subagent {
            parent_session_id,
            child_session_id,
            description,
            ..
        } = &report.recovery
        else {
            return Ok(());
        };
        let now = now() as i64;
        let recovery = serde_json::to_string(&report.recovery).unwrap_or_default();
        c.execute(
            "INSERT INTO job (notification_id, id, session_id, child_session_id, kind, title, status, output, error, recovery, time_created, time_updated) \
             VALUES (?1, ?2, ?3, ?2, 'subagent', ?4, ?5, ?6, ?7, ?8, ?9, ?10) \
             ON CONFLICT (notification_id) DO UPDATE SET status = ?5, output = ?6, error = ?7, recovery = ?8, time_updated = ?10",
            rusqlite::params![
                report.notification_id,
                child_session_id,
                parent_session_id,
                description,
                report.status.as_str(),
                report.output,
                report.error,
                recovery,
                report.started_at.map(|t| t as i64).unwrap_or(now),
                now,
            ],
        )?;
        Ok(())
    }

    /// `deleteBackgroundRow`: pure SQL, for use inside a commit.
    pub fn delete_background_row(
        c: &rusqlite::Connection,
        notification_id: &str,
    ) -> rusqlite::Result<()> {
        c.execute(
            "DELETE FROM job WHERE notification_id = ?",
            [notification_id],
        )?;
        Ok(())
    }
}

/// `RecoverySchema` decoding: the session ids must be `Session.ID`s (starting with `ses`).
pub(super) fn decode_recovery(text: &str) -> Option<JobRecovery> {
    let recovery: JobRecovery = serde_json::from_str(text).ok()?;
    let ids: Vec<&str> = match &recovery {
        JobRecovery::Shell { session_id, .. }
        | JobRecovery::Image { session_id, .. }
        | JobRecovery::Video { session_id, .. }
        | JobRecovery::Codemode { session_id, .. } => {
            vec![session_id]
        }
        JobRecovery::Subagent {
            parent_session_id,
            child_session_id,
            ..
        } => vec![parent_session_id, child_session_id],
    };
    ids.iter()
        .all(|id| id.starts_with("ses"))
        .then_some(recovery)
}

/// `JobList.item(info, recovery)`: the listed shape of one live job; none without a recovery.
pub(super) fn listed(info: &JobInfo, recovery: &Option<JobRecovery>) -> Option<ListedJob> {
    Some(ListedJob {
        id: info.id.clone(),
        status: info.status,
        title: info.title.clone(),
        started: info.started_at,
        completed: info.completed_at,
        recovery: recovery.clone()?,
    })
}

/// A background job as `experimental.job.list` reports it (`JobList.Item`, the schema's `Job.Info`).
#[derive(Debug, Clone, PartialEq)]
pub struct ListedJob {
    pub id: String,
    pub status: JobStatus,
    pub title: Option<String>,
    pub started: u64,
    pub completed: Option<u64>,
    pub recovery: JobRecovery,
}

impl ListedJob {
    pub fn kind(&self) -> &'static str {
        recovery_kind(&self.recovery)
    }

    /// The owning session: a subagent's parent.
    pub fn session_id(&self) -> &str {
        owner_session(&self.recovery)
    }

    /// The listed shape as JSON (`Job.Info`, in the schema's key order).
    pub fn to_value(&self) -> Value {
        let mut out = serde_json::Map::new();
        out.insert("kind".into(), Value::from(self.kind()));
        out.insert("id".into(), Value::from(self.id.clone()));
        out.insert("sessionID".into(), Value::from(self.session_id()));
        out.insert("status".into(), Value::from(self.status.as_str()));
        if let Some(title) = &self.title {
            out.insert("title".into(), Value::from(title.clone()));
        }
        let mut time = serde_json::Map::new();
        time.insert("started".into(), Value::from(self.started));
        if let Some(completed) = self.completed {
            time.insert("completed".into(), Value::from(completed));
        }
        out.insert("time".into(), Value::Object(time));
        match &self.recovery {
            JobRecovery::Shell {
                shell_id, command, ..
            } => {
                out.insert("shellID".into(), Value::from(shell_id.clone()));
                out.insert("command".into(), Value::from(command.clone()));
            }
            JobRecovery::Subagent {
                child_session_id,
                agent,
                description,
                ..
            } => {
                out.insert(
                    "childSessionID".into(),
                    Value::from(child_session_id.clone()),
                );
                out.insert("agent".into(), Value::from(agent.clone()));
                out.insert("description".into(), Value::from(description.clone()));
            }
            JobRecovery::Image { path, model, .. } => {
                out.insert("path".into(), Value::from(path.clone()));
                out.insert("model".into(), Value::from(model.clone()));
            }
            JobRecovery::Video { path, .. } => {
                out.insert("path".into(), Value::from(path.clone()));
            }
            JobRecovery::Codemode { .. } => {}
        }
        Value::Object(out)
    }
}

/// `SessionBackground.ListFilter`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ListFilter {
    pub session_id: Option<String>,
    pub kind: Option<String>,
    pub status: Option<JobStatus>,
    pub descendants: bool,
}

/// `SessionBackground.list`: the background jobs matching the kind and status, and with a session, the ones it owns
/// or, with `descendants`, the ones any session descending from it owns. `parent` gives a session's parent.
pub fn list_background(
    jobs: Vec<ListedJob>,
    filter: &ListFilter,
    parent: impl Fn(&str) -> Option<String>,
) -> Vec<ListedJob> {
    let items = jobs
        .into_iter()
        .filter(|item| {
            filter
                .kind
                .as_deref()
                .is_none_or(|kind| item.kind() == kind)
        })
        .filter(|item| filter.status.is_none_or(|status| item.status == status));
    let Some(session) = filter.session_id.as_deref() else {
        return items.collect();
    };
    if !filter.descendants {
        return items.filter(|item| item.session_id() == session).collect();
    }
    let mut parents: HashMap<String, Option<String>> = HashMap::new();
    let mut descends = |from: &str| {
        let mut seen = std::collections::HashSet::new();
        let mut current = Some(from.to_string());
        while let Some(id) = current {
            if id == session {
                return true;
            }
            if !seen.insert(id.clone()) {
                return false;
            }
            current = parents
                .entry(id.clone())
                .or_insert_with(|| parent(&id))
                .clone();
        }
        false
    };
    items.filter(|item| descends(item.session_id())).collect()
}
