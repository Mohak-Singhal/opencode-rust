//! Background/foreground jobs (`core/src/job.ts`) and subagent jobs
//! (`core/session/subagent-job.ts`, `subagent-completion.ts`).
//!
//! Backgrounded jobs with a recovery descriptor are kept in the SQLite `job` table (`core/src/job/sql.ts`,
//! migration `20261030054400_job`) until their completion notice is admitted, so a restart can settle them.

use std::collections::HashMap;
use std::sync::Arc;

use futures::future::BoxFuture;
use indexmap::IndexMap;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use oc_storage::Database;
use oc_tools::host::{JobBlockResult, JobInfo, JobRecovery, JobStatus};

mod background;
mod control;
mod subagent;

use background::listed;
pub use background::{ListFilter, ListedJob, list_background};
pub use subagent::{
    SubagentNotice, deliver_subagent, format_body, outstanding, parse_status, start_subagent,
    subagent_notice, subagent_text,
};

const COMPLETED_LIMIT: usize = 25;
pub const NO_TEXT: &str = "Subagent completed without a text response.";

type Done = Arc<watch::Sender<Option<JobInfo>>>;

struct Active {
    info: JobInfo,
    done: Done,
    backgrounded: Done,
    cancel: CancellationToken,
    generation: u64,
    blocking: HashMap<String, u32>,
    is_bg: bool,
    /// A subagent generation whose busy period is reporting (`prepareSubagentReport`): its outbox row belongs to the
    /// settlement commit, and a new start begins a fresh generation.
    settling: bool,
    consumed: bool,
    /// The generation already reported once.
    reported: bool,
    /// Stopped by an explicit caller cancel, not by teardown.
    cancelled_by_caller: bool,
    recovery: Option<JobRecovery>,
    /// `info.metadata.sessionID`, which `matchesSession` checks first.
    metadata_session: Option<String>,
}

/// `Job.start` input (`StartInput`).
pub struct StartInput {
    pub id: String,
    pub kind: String,
    pub title: Option<String>,
    /// The `sessionID` of the job's metadata (a shell job's session).
    pub metadata_session: Option<String>,
    pub recovery: Option<JobRecovery>,
    /// Reuse this notification ID (a recovered job's row).
    pub notification_id: Option<String>,
    /// Start in the background: with a recovery, the row is written before the run starts.
    pub background: bool,
    pub run: BoxFuture<'static, Result<String, String>>,
}

/// `Job.SubagentReportState`: whether the busy period that just settled reports for a backgrounded subagent job.
#[derive(Debug, Clone, PartialEq)]
pub enum SubagentReportState {
    Background {
        notification_id: String,
        recovery: JobRecovery,
        started_at: u64,
    },
    None,
}

/// `Job.SubagentOutboxReport`: the formatted report a settlement commit writes to the job row.
#[derive(Debug, Clone, PartialEq)]
pub struct SubagentOutboxReport {
    pub notification_id: String,
    pub recovery: JobRecovery,
    pub status: JobStatus,
    pub output: Option<String>,
    pub error: Option<String>,
    pub started_at: Option<u64>,
}

/// `ownerSessionID`: the parent session for a subagent.
fn owner_session(recovery: &JobRecovery) -> &str {
    match recovery {
        JobRecovery::Shell { session_id, .. }
        | JobRecovery::Image { session_id, .. }
        | JobRecovery::Video { session_id, .. }
        | JobRecovery::Codemode { session_id, .. } => session_id,
        JobRecovery::Subagent {
            parent_session_id, ..
        } => parent_session_id,
    }
}

/// `recoveryTitle`: the job's own title, else the shell command, subagent description or image/video path.
fn recovery_title<'a>(job: &'a Active, recovery: &'a JobRecovery) -> &'a str {
    if let Some(title) = &job.info.title {
        return title;
    }
    match recovery {
        JobRecovery::Shell { command, .. } => command,
        JobRecovery::Subagent { description, .. } => description,
        JobRecovery::Image { path, .. } | JobRecovery::Video { path, .. } => path,
        JobRecovery::Codemode { .. } => crate::codemode_job::TITLE,
    }
}

fn recovery_kind(recovery: &JobRecovery) -> &'static str {
    match recovery {
        JobRecovery::Shell { .. } => "shell",
        JobRecovery::Subagent { .. } => "subagent",
        JobRecovery::Image { .. } => "image",
        JobRecovery::Video { .. } => "video",
        JobRecovery::Codemode { .. } => "codemode",
    }
}

/// `matchesSession`
fn matches_session(job: &Active, session: &str) -> bool {
    if job.metadata_session.as_deref() == Some(session) || job.blocking.contains_key(session) {
        return true;
    }
    match &job.recovery {
        None => false,
        Some(JobRecovery::Subagent {
            parent_session_id,
            child_session_id,
            ..
        }) => parent_session_id == session || child_session_id == session,
        Some(
            JobRecovery::Shell { session_id, .. }
            | JobRecovery::Image { session_id, .. }
            | JobRecovery::Video { session_id, .. }
            | JobRecovery::Codemode { session_id, .. },
        ) => session_id == session,
    }
}

pub struct Jobs {
    db: Database,
    jobs: Mutex<IndexMap<String, Active>>,
    generation: Mutex<u64>,
    /// Told the listed shape of a job with a recovery that started in the background, moved there, or ended
    /// (`experimental.job.updated`, 2.4.1): clients follow listed jobs through it instead of polling the list.
    updated: parking_lot::RwLock<Option<UpdatedFn>>,
}

/// Called with the listed job and whether the change happened at the job's location (its session's): a change a
/// global request made, such as a cancel through the job API, has none.
pub type UpdatedFn = Arc<dyn Fn(ListedJob, bool) + Send + Sync>;

fn now() -> u64 {
    oc_schema::id::now_ms()
}

async fn await_some(mut rx: watch::Receiver<Option<JobInfo>>) -> JobInfo {
    loop {
        if let Some(v) = rx.borrow().clone() {
            return v;
        }
        if rx.changed().await.is_err() {
            futures::future::pending::<()>().await;
        }
    }
}

impl Jobs {
    pub fn new(db: Database) -> Self {
        Jobs {
            db,
            jobs: Mutex::new(IndexMap::new()),
            generation: Mutex::new(0),
            updated: Default::default(),
        }
    }

    /// `persistBackground`: upsert on `notification_id`; a conflict only updates the status, output, error,
    /// recovery and update time.
    fn persist(&self, job: &Active) {
        let (Some(recovery), Some(nid)) = (&job.recovery, &job.info.notification_id) else {
            return;
        };
        let child = match recovery {
            JobRecovery::Subagent {
                child_session_id, ..
            } => Some(child_session_id.as_str()),
            _ => None,
        };
        let recovery_json = serde_json::to_string(recovery).unwrap_or_default();
        let now = now() as i64;
        let result = self.db.with(|c| {
            c.execute(
                "INSERT INTO job (notification_id, id, session_id, child_session_id, kind, title, status, output, error, recovery, time_created, time_updated) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12) \
                 ON CONFLICT (notification_id) DO UPDATE SET status = ?7, output = ?8, error = ?9, recovery = ?10, time_updated = ?12",
                rusqlite::params![
                    nid,
                    job.info.id,
                    owner_session(recovery),
                    child,
                    recovery_kind(recovery),
                    recovery_title(job, recovery),
                    job.info.status.as_str(),
                    job.info.output,
                    job.info.error,
                    recovery_json,
                    job.info.started_at as i64,
                    now,
                ],
            )
        });
        if let Err(e) = result {
            tracing::error!(error = %e, notificationID = nid.as_str(), "failed to persist background job");
        }
    }

    /// Subscribes to job updates (see [`Jobs::updated`]); a later subscription replaces the earlier one.
    pub fn on_updated(&self, f: UpdatedFn) {
        *self.updated.write() = Some(f);
    }

    /// `updated(listed(info, recovery))`: only jobs with a recovery are listed.
    fn publish_updated(&self, listed: Option<ListedJob>) {
        self.publish_updated_at(listed, true);
    }

    fn publish_updated_at(&self, listed: Option<ListedJob>, located: bool) {
        let Some(listed) = listed else { return };
        let f = self.updated.read().clone();
        if let Some(f) = f {
            f(listed, located);
        }
    }

    fn consume(&self, id: &str, generation: u64) {
        let mut jobs = self.jobs.lock();
        let Some(job) = jobs.get_mut(id) else { return };
        if job.generation != generation || job.info.status == JobStatus::Running || job.consumed {
            return;
        }
        job.consumed = true;
        // Order history by first consumption, not by start time or later reads.
        let entry = jobs.shift_remove(id).unwrap();
        jobs.insert(id.to_string(), entry);
        let completed: Vec<String> = jobs
            .iter()
            .filter(|(_, j)| j.consumed && j.info.notification_id.is_none())
            .map(|(k, _)| k.clone())
            .collect();
        if completed.len() > COMPLETED_LIMIT {
            for k in &completed[..completed.len() - COMPLETED_LIMIT] {
                jobs.shift_remove(k);
            }
        }
    }

    pub fn get(&self, id: &str) -> Option<JobInfo> {
        self.jobs.lock().get(id).map(|j| j.info.clone())
    }

    pub fn start(
        self: &Arc<Self>,
        id: String,
        kind: String,
        title: Option<String>,
        recovery: Option<JobRecovery>,
        run: BoxFuture<'static, Result<String, String>>,
    ) -> JobInfo {
        self.start_with(id, kind, title, None, recovery, run)
    }

    /// [`Jobs::start`] with the `sessionID` of the job's metadata (a shell job's session).
    pub fn start_with(
        self: &Arc<Self>,
        id: String,
        kind: String,
        title: Option<String>,
        metadata_session: Option<String>,
        recovery: Option<JobRecovery>,
        run: BoxFuture<'static, Result<String, String>>,
    ) -> JobInfo {
        self.start_input(StartInput {
            id,
            kind,
            title,
            metadata_session,
            recovery,
            notification_id: None,
            background: false,
            run,
        })
    }
}

#[cfg(test)]
mod completion_tests;
