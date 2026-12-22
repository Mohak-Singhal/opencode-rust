//! Starting, settling, waiting on, backgrounding, and cancelling jobs.

use std::collections::HashMap;
use std::sync::Arc;

use oc_tools::host::{JobBlockResult, JobInfo, JobRecovery, JobStatus};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::{Active, Done, Jobs, StartInput, await_some, matches_session, now};
use crate::job::background::listed;

impl Jobs {
    /// Running jobs directly owned by a session, without backgrounding foreground work.
    pub fn running_for_session(&self, session: &str) -> Vec<JobInfo> {
        self.jobs
            .lock()
            .values()
            .filter(|job| job.info.status == JobStatus::Running && matches_session(job, session))
            .map(|job| job.info.clone())
            .collect()
    }

    pub fn code_mode_worker_jobs(&self, session: &str) -> Vec<oc_tools::host::CodeModeWorkerJob> {
        self.jobs
            .lock()
            .values()
            .filter_map(|job| {
                let owner = job
                    .metadata_session
                    .as_deref()
                    .or_else(|| job.recovery.as_ref().map(super::owner_session));
                if job.info.status != JobStatus::Running || owner != Some(session) {
                    return None;
                }
                let command = match &job.recovery {
                    Some(JobRecovery::Shell { command, .. }) => Some(command.clone()),
                    _ => None,
                };
                if !matches!(job.info.kind.as_str(), "shell" | "codemode") {
                    return None;
                }
                Some(oc_tools::host::CodeModeWorkerJob {
                    id: job.info.id.clone(),
                    kind: job.info.kind.clone(),
                    title: job.info.title.clone().unwrap_or_else(|| {
                        command
                            .clone()
                            .unwrap_or_else(|| crate::codemode::job::TITLE.into())
                    }),
                    command,
                    started_at: job.info.started_at as i64,
                })
            })
            .collect()
    }

    /// `Job.start`: a running job with this ID is joined (unless its generation is settling a report); otherwise a
    /// new generation starts. Background work with a recovery is written to the `job` table before its run starts.
    pub fn start_input(self: &Arc<Self>, input: StartInput) -> JobInfo {
        let StartInput {
            id,
            kind,
            title,
            metadata_session,
            recovery,
            notification_id,
            background,
            run,
        } = input;
        let mut jobs = self.jobs.lock();
        if let Some(existing) = jobs
            .get(&id)
            .filter(|j| j.info.status == JobStatus::Running && !j.settling)
        {
            return existing.info.clone();
        }
        let generation = {
            let mut g = self.generation.lock();
            *g += 1;
            *g
        };
        let notification_id = notification_id
            .or_else(|| (background && recovery.is_some()).then(oc_schema::id::message));
        let info = JobInfo {
            id: id.clone(),
            kind,
            title,
            status: JobStatus::Running,
            started_at: now(),
            completed_at: None,
            output: None,
            error: None,
            notification_id,
        };
        let cancel = CancellationToken::new();
        let done: Done = Arc::new(watch::channel(None).0);
        let job = Active {
            info: info.clone(),
            done: done.clone(),
            backgrounded: Arc::new(watch::channel(None).0),
            cancel: cancel.clone(),
            generation,
            blocking: HashMap::new(),
            is_bg: background,
            settling: false,
            consumed: false,
            reported: false,
            cancelled_by_caller: false,
            recovery,
            metadata_session,
        };
        // Background work becomes durable before its run starts, so no drain can observe an unmarked period.
        if job.is_bg {
            self.persist(&job);
        }
        let started = job
            .is_bg
            .then(|| listed(&job.info, &job.recovery))
            .flatten();
        jobs.insert(id.clone(), job);
        drop(jobs);
        self.publish_updated(started);
        let this = self.clone();
        let base = info.clone();
        // The job's fiber is forked from the caller's and keeps its trace (a tool's job: the drain's).
        tokio::spawn(oc_util::trace::inherit(async move {
            let exit = tokio::select! {
                r = run => Some(r),
                _ = cancel.cancelled() => None,
            };
            this.settle(&id, generation, &done, base, exit);
        }));
        info
    }

    pub(super) fn settle(
        &self,
        id: &str,
        generation: u64,
        done: &Done,
        base: JobInfo,
        exit: Option<Result<String, String>>,
    ) {
        let completed_at = now();
        let terminal = |info: &mut JobInfo| {
            info.completed_at = Some(completed_at);
            match &exit {
                Some(Ok(o)) => {
                    info.status = JobStatus::Completed;
                    info.output = Some(o.clone());
                }
                Some(Err(e)) => {
                    info.status = JobStatus::Error;
                    info.error = Some(e.clone());
                }
                None => info.status = JobStatus::Cancelled,
            }
        };
        let mut jobs = self.jobs.lock();
        let Some(job) = jobs.get_mut(id).filter(|j| j.generation == generation) else {
            // A newer generation replaced this one. Its waiters still need their result.
            drop(jobs);
            if done.borrow().is_none() {
                let mut info = base;
                terminal(&mut info);
                let _ = done.send_replace(Some(info));
            }
            return;
        };
        if job.info.status != JobStatus::Running {
            return;
        }
        job.blocking.clear();
        terminal(&mut job.info);
        let snapshot = job.info.clone();
        let ended = listed(&snapshot, &job.recovery);
        if job.consumed {
            // A consumed job's notification row is gone; persisting here would resurrect it.
            jobs.shift_remove(id);
        } else if snapshot.status != JobStatus::Cancelled && !job.settling {
            // A settling generation's row belongs to the settlement commit.
            let job = &jobs[id];
            self.persist(job);
        }
        drop(jobs);
        let _ = done.send_replace(Some(snapshot));
        self.publish_updated(ended);
    }

    pub async fn wait(&self, id: &str) -> Option<JobInfo> {
        let (rx, generation, recoverable) = {
            let jobs = self.jobs.lock();
            let job = jobs.get(id)?;
            if job.info.status != JobStatus::Running {
                let info = job.info.clone();
                let (g, r) = (job.generation, job.recovery.is_some());
                drop(jobs);
                if !r {
                    self.consume(id, g);
                }
                return Some(info);
            }
            (job.done.subscribe(), job.generation, job.recovery.is_some())
        };
        let info = await_some(rx).await;
        if !recoverable {
            self.consume(id, generation);
        }
        Some(info)
    }

    pub async fn block(&self, id: &str, session: &str) -> Option<JobBlockResult> {
        self.block_under(id, session, None).await
    }

    /// [`Jobs::block`] from work running inside the job `parent` (`Job.BlockingParent`, 2.3.1 #64343): a
    /// session-wide background request releases the outer blocker, while nested waits keep their own deadlines, so
    /// only a wait on the parent itself counts the session as blocking.
    pub async fn block_under(
        &self,
        id: &str,
        session: &str,
        parent: Option<&str>,
    ) -> Option<JobBlockResult> {
        let tracks_session = parent.is_none_or(|parent| parent == id);
        let (done, bg, generation) = {
            let mut jobs = self.jobs.lock();
            let job = jobs.get_mut(id)?;
            if job.info.status != JobStatus::Running {
                let (info, g) = (job.info.clone(), job.generation);
                drop(jobs);
                self.consume(id, g);
                return Some(JobBlockResult::Finished(info));
            }
            if job.is_bg {
                return Some(JobBlockResult::Backgrounded(job.info.clone()));
            }
            if tracks_session {
                *job.blocking.entry(session.to_string()).or_default() += 1;
            }
            (
                job.done.subscribe(),
                job.backgrounded.subscribe(),
                job.generation,
            )
        };
        let outcome = tokio::select! {
            info = await_some(done) => { self.consume(id, generation); JobBlockResult::Finished(info) }
            info = await_some(bg) => JobBlockResult::Backgrounded(info),
        };
        let mut jobs = self.jobs.lock();
        if let Some(job) = jobs.get_mut(id).filter(|_| tracks_session)
            && job.info.status == JobStatus::Running
            && !job.is_bg
            && let Some(c) = job.blocking.get_mut(session)
        {
            *c -= 1;
            if *c == 0 {
                job.blocking.remove(session);
            }
        }
        Some(outcome)
    }

    pub(super) fn mark_background(&self, job: &mut Active) {
        job.is_bg = true;
        job.blocking.clear();
        if job.recovery.is_some() && job.info.notification_id.is_none() {
            job.info.notification_id = Some(oc_schema::id::message());
        }
        self.persist(job);
    }

    pub fn background(&self, id: &str) -> Option<JobInfo> {
        let mut jobs = self.jobs.lock();
        let job = jobs.get_mut(id)?;
        if job.info.status != JobStatus::Running && job.recovery.is_none() {
            return None;
        }
        if job.is_bg {
            return Some(job.info.clone());
        }
        self.mark_background(job);
        let _ = job.backgrounded.send_replace(Some(job.info.clone()));
        let (info, moved) = (job.info.clone(), listed(&job.info, &job.recovery));
        drop(jobs);
        self.publish_updated(moved);
        Some(info)
    }

    pub fn background_all(&self, session: &str, kind: Option<&str>) -> Vec<JobInfo> {
        let mut out = Vec::new();
        let mut moved = Vec::new();
        let mut jobs = self.jobs.lock();
        for job in jobs.values_mut() {
            if job.info.status != JobStatus::Running
                || job.is_bg
                || kind.is_some_and(|k| job.info.kind != k)
                || !job.blocking.contains_key(session)
            {
                continue;
            }
            self.mark_background(job);
            let _ = job.backgrounded.send_replace(Some(job.info.clone()));
            out.push(job.info.clone());
            moved.push(listed(&job.info, &job.recovery));
        }
        drop(jobs);
        for listed in moved {
            self.publish_updated(listed);
        }
        out
    }

    pub fn cancel(&self, id: &str) -> Option<JobInfo> {
        self.cancel_internal(id, true, true, false)
    }

    /// `Job.isCancelled`: the job was cancelled by a caller (`cancel`), as opposed to a quiet
    /// teardown cancel (`cancelSession`, persist=false) whose outcome stays silent.
    pub fn is_cancelled_by_caller(&self, id: &str) -> bool {
        self.jobs
            .lock()
            .get(id)
            .is_some_and(|job| job.cancelled_by_caller)
    }

    /// [`Jobs::cancel`] for a global request (`POST /api/experimental/job/{id}/cancel`): its update has no location.
    pub fn cancel_unlocated(&self, id: &str) -> Option<JobInfo> {
        self.cancel_internal(id, true, false, false)
    }

    /// `Job.cancel(id, { quiet })` (v2.6.7): when `quiet` is true, settling work is left alone, no cancelled outbox
    /// row is persisted, and any existing background row is removed so no completion notice follows.
    pub fn cancel_unlocated_with_quiet(&self, id: &str, quiet: bool) -> Option<JobInfo> {
        self.cancel_internal(id, !quiet, false, quiet)
    }

    pub(super) fn cancel_internal(
        &self,
        id: &str,
        persist: bool,
        located: bool,
        quiet: bool,
    ) -> Option<JobInfo> {
        let mut jobs = self.jobs.lock();
        let job = jobs.get_mut(id)?;
        let generation = job.generation;
        if job.info.status != JobStatus::Running {
            let info = job.info.clone();
            drop(jobs);
            self.consume(id, generation);
            return Some(info);
        }
        // Settling work is already reporting its outcome, so a quiet cancel can't keep it from notifying.
        if quiet && job.settling {
            return Some(job.info.clone());
        }
        job.blocking.clear();
        job.cancelled_by_caller = persist || quiet;
        job.info.status = JobStatus::Cancelled;
        job.info.completed_at = Some(now());
        let info = job.info.clone();
        // Settling work owns its outbox row: the settlement commit writes or deletes it.
        if quiet {
            if let Some(notification_id) = job.info.notification_id.as_deref()
                && let Err(e) = self
                    .db
                    .with(|c| Jobs::delete_background_row(c, notification_id))
            {
                tracing::error!(error = %e, notificationID = notification_id, "failed to delete quietly cancelled background job");
            }
        } else if persist && !job.settling {
            self.persist(job);
        }
        let (done, cancel) = (job.done.clone(), job.cancel.clone());
        let ended = listed(&info, &job.recovery);
        drop(jobs);
        let _ = done.send_replace(Some(info.clone()));
        self.publish_updated_at(ended, located);
        cancel.cancel();
        self.consume(id, generation);
        Some(info)
    }

    /// `cancelSession` (on session delete): cancel the running jobs that belong to the session (by metadata,
    /// blocking sessions, or recovery owner or child) without persisting them, delete their `job` rows, and
    /// forget every matching job.
    pub fn cancel_session(&self, session: &str) -> Vec<JobInfo> {
        let ids: Vec<String> = self
            .jobs
            .lock()
            .values()
            .filter(|j| j.info.status == JobStatus::Running && matches_session(j, session))
            .map(|j| j.info.id.clone())
            .collect();
        let cancelled = ids
            .iter()
            .filter_map(|id| self.cancel_internal(id, false, true, false))
            .collect();
        if let Err(e) = self.db.with(|c| {
            c.execute(
                "DELETE FROM job WHERE session_id = ?1 OR child_session_id = ?1",
                [session],
            )
        }) {
            tracing::error!(error = %e, sessionID = session, "failed to delete the session's background jobs");
        }
        self.jobs.lock().retain(|_, j| !matches_session(j, session));
        cancelled
    }
}
