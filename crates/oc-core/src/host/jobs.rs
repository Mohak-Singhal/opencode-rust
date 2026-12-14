//! Background job and subagent job operations the host exposes to tools.

use super::CoreHost;
use oc_tools::host::*;

impl CoreHost {
    pub(super) async fn job_start(&self, start: JobStart) -> Result<JobInfo, String> {
        let metadata_session = start
            .metadata
            .get("sessionID")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        Ok(self.app.jobs.start_with(
            start.id,
            start.kind,
            start.title,
            metadata_session,
            start.recovery,
            start.run,
        ))
    }

    pub(super) async fn job_block(
        &self,
        id: &str,
        session_id: &str,
    ) -> Result<Option<JobBlockResult>, String> {
        Ok(self
            .app
            .jobs
            .block_under(id, session_id, self.blocking_parent.as_deref())
            .await)
    }

    pub(super) async fn job_background(&self, id: &str) -> Result<Option<JobInfo>, String> {
        Ok(self.app.jobs.background(id))
    }

    pub(super) async fn job_wait(&self, id: &str) -> Result<Option<JobInfo>, String> {
        Ok(self.app.jobs.wait(id).await)
    }

    pub(super) async fn job_cancel(&self, id: &str) -> Result<(), String> {
        self.app.jobs.cancel(id);
        Ok(())
    }

    pub(super) async fn job_complete_background(
        &self,
        notification_id: &str,
    ) -> Result<(), String> {
        self.app.jobs.complete_background(notification_id);
        Ok(())
    }

    pub(super) async fn subagent_job_start(&self, recovery: JobRecovery) -> Result<(), String> {
        if !matches!(recovery, JobRecovery::Subagent { .. }) {
            return Err("not a subagent".into());
        }
        crate::job::start_subagent(&self.app, recovery, None);
        Ok(())
    }

    pub(super) async fn subagent_running(&self, session_id: &str) -> bool {
        self.app
            .coordinator
            .get()
            .is_some_and(|c| c.is_active(session_id))
            || self
                .app
                .jobs
                .get(session_id)
                .is_some_and(|j| j.status == JobStatus::Running)
    }
}
