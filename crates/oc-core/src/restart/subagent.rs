//! Recovery of subagent job rows: replaying finished reports and counting resume attempts of running children.

use rusqlite::OptionalExtension;

use oc_tools::host::{JobRecovery, JobStatus};

use super::{Background, Notices, RESUME_EXHAUSTED};
use crate::job::subagent_notice;
use crate::runner::Engine;
use crate::session::SessionError as Admission;

impl Engine {
    /// `deliverSubagentSafe`: replay a formatted report. A deleted parent acknowledges the row; a conflicting
    /// notification ID keeps it for the next boot; any other failure is logged and keeps it too.
    async fn deliver_subagent_safe(
        &self,
        notices: &Notices,
        bg_nid: &str,
        recovery: &JobRecovery,
        status: JobStatus,
        output: Option<String>,
        error: Option<String>,
    ) {
        let JobRecovery::Subagent {
            parent_session_id,
            child_session_id,
            ..
        } = recovery
        else {
            return;
        };
        let Some(notice) =
            subagent_notice(status, output, error, Some(bg_nid.to_string()), recovery)
        else {
            return;
        };
        match notices.synthetic(&self.app, notice).await {
            Ok(()) => self.app.jobs.complete_background(bg_nid),
            Err(Admission::NotFound(_)) => self.app.jobs.complete_background(bg_nid),
            Err(Admission::PromptConflict(_)) => tracing::warn!(
                notificationID = bg_nid,
                parentSessionID = parent_session_id.as_str(),
                childSessionID = child_session_id.as_str(),
                "Failed to admit recovered subagent notification due to ID conflict"
            ),
            Err(e) => {
                if self.app.sessions.get(parent_session_id).is_err() {
                    self.app.jobs.complete_background(bg_nid);
                } else {
                    tracing::warn!(
                        notificationID = bg_nid,
                        parentSessionID = parent_session_id.as_str(),
                        childSessionID = child_session_id.as_str(),
                        error = %e,
                        "Unexpected failure delivering recovered subagent notification"
                    );
                }
            }
        }
    }

    /// `recoverSubagent`: replay a finished row, terminalize a child past its budget, or count its attempt and report
    /// it as resumable (it starts only after every suspended session counted its own).
    pub(super) async fn recover_subagent(
        &self,
        bg: &Background,
        notices: &Notices,
    ) -> anyhow::Result<bool> {
        let JobRecovery::Subagent {
            parent_session_id,
            child_session_id,
            ..
        } = &bg.recovery
        else {
            return Ok(false);
        };
        let parent_of_child: Option<Option<String>> = self
            .app
            .db
            .with(|c| {
                c.query_row(
                    "SELECT parent_id FROM session_v2 WHERE id = ?",
                    [child_session_id],
                    |r| r.get(0),
                )
                .optional()
            })
            .ok()
            .flatten();
        let parent_exists = self.app.sessions.get(parent_session_id).is_ok();
        if parent_of_child.flatten().as_deref() != Some(parent_session_id.as_str())
            || !parent_exists
        {
            self.app.jobs.complete_background(&bg.notification_id);
            return Ok(false);
        }
        if bg.status != JobStatus::Running {
            // The outbox row already holds the formatted result; replay it without touching the child.
            self.deliver_subagent_safe(
                notices,
                &bg.notification_id,
                &bg.recovery,
                bg.status,
                bg.output.clone(),
                bg.error.clone(),
            )
            .await;
            return Ok(false);
        }
        if self.app.coordinator().is_active(child_session_id) {
            return Ok(false);
        }
        // An exhausted child is terminalized directly on the bus, outside the coordinator, so no report settles it.
        if !self.prepare_resume(child_session_id).await? {
            self.deliver_subagent_safe(
                notices,
                &bg.notification_id,
                &bg.recovery,
                JobStatus::Error,
                None,
                Some(RESUME_EXHAUSTED.into()),
            )
            .await;
            return Ok(false);
        }
        Ok(true)
    }
}
