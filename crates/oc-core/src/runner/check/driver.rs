//! The execution driver and git snapshots a checked run settles through.

use super::super::Engine;
use crate::coordinator::{DrainError, Driver, Exit, Reason};
use crate::inbox::Scope;
use crate::step;
use async_trait::async_trait;
use oc_schema::event::{InterruptReason, SessionEvent};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub(in super::super) struct GitSnapshots(pub(in super::super) Arc<oc_git::Snapshots>);

#[async_trait]
impl step::Snapshotter for GitSnapshots {
    async fn capture(&self) -> Option<String> {
        self.0.capture().await.map(|t| t.0)
    }
    async fn files(&self, from: &str, to: &str) -> Option<Vec<String>> {
        self.0
            .files(&oc_git::TreeId(from.into()), &oc_git::TreeId(to.into()))
            .await
            .ok()
    }
}

pub(in super::super) struct ExecutionDriver {
    pub(in super::super) engine: Arc<Engine>,
    pub(in super::super) report: crate::subagent_report::SubagentReport,
}

#[async_trait]
impl Driver for ExecutionDriver {
    async fn started(&self, key: &str) {
        let jobs = &self.engine.app.jobs;
        // Bind before the started commit so a cancel arriving in that window still matches this generation.
        let before = jobs.current_generation(key);
        let r = self.engine.app.bus.commit_with(
            vec![
                SessionEvent::ExecutionStarted {
                    session_id: key.into(),
                }
                .into(),
            ],
            |c, _, _| Ok(crate::session::Sessions::claim(c, key)?),
        );
        match r {
            Ok(events) => {
                let seq = events
                    .first()
                    .and_then(|e| e.durable.as_ref())
                    .map(|d| d.seq)
                    .unwrap_or(0);
                let bound = if before.is_some_and(|b| b.1) {
                    before
                } else {
                    jobs.current_generation(key)
                };
                self.report.started(
                    key,
                    crate::subagent_report::Period {
                        started_seq: seq,
                        bound_generation: bound.filter(|b| b.1).map(|b| b.0),
                    },
                );
            }
            Err(e) => {
                tracing::error!(sessionID = key, error = %e, "Failed to publish Session execution lifecycle")
            }
        }
    }

    async fn drain(
        &self,
        key: &str,
        force: bool,
        scope: Scope,
        cancel: CancellationToken,
    ) -> Result<(), DrainError> {
        let r = self.engine.drain(key, force, scope, cancel).await;
        if let Err(DrainError::Failed(e)) = &r {
            tracing::error!(sessionID = key, error = %e, "Failed to drain Session");
        }
        r
    }

    /// One terminal observation per busy period: the terminal event, the claim release and the subagent report
    /// commit together; the report is delivered after the commit.
    async fn settled(&self, key: &str, exit: &Exit, reason: Option<Reason>) {
        use crate::subagent_report::Outcome;
        let app = &self.engine.app;
        let bus = &app.bus;
        let (event, outcome) = match exit {
            Exit::Success => (
                SessionEvent::ExecutionSucceeded {
                    session_id: key.into(),
                },
                Outcome::Succeeded,
            ),
            Exit::Interrupted => {
                let reason = match reason.unwrap_or(Reason::Shutdown) {
                    Reason::User => InterruptReason::User,
                    Reason::Shutdown => InterruptReason::Shutdown,
                    Reason::Inactivity => InterruptReason::Inactivity,
                };
                // Not an error, but the one trace of who stopped a run: the reason is not stored with the session.
                tracing::info!(sessionID = key, reason = ?reason, "Session execution interrupted");
                if reason == InterruptReason::Shutdown {
                    self.report.clear(key);
                    // Shutdown keeps the claim and the running job row for restart continuity.
                    let ev = vec![
                        SessionEvent::ExecutionInterrupted {
                            session_id: key.into(),
                            reason,
                        }
                        .into(),
                    ];
                    if let Err(e) = bus.commit(ev) {
                        tracing::error!(sessionID = key, error = %e, "Failed to publish Session execution lifecycle");
                    }
                    return;
                }
                (
                    SessionEvent::ExecutionInterrupted {
                        session_id: key.into(),
                        reason,
                    },
                    Outcome::Interrupted,
                )
            }
            Exit::Failure(e) => {
                let error = crate::errors::unknown(e);
                let message = error.message.clone();
                (
                    SessionEvent::ExecutionFailed {
                        session_id: key.into(),
                        error,
                    },
                    Outcome::Failed(message),
                )
            }
        };
        let interrupted = outcome == Outcome::Interrupted;
        // Claim the job generation before cancelling it so the settlement commit owns its outbox row.
        let settlement = self.report.prepare(app, key, outcome);
        if interrupted {
            // `jobs.cancel(sessionID)`: the job named after the session, i.e. a subagent run of this child.
            // This terminal lifecycle runs outside a location-scoped request upstream, so its job update is global.
            app.jobs.cancel_unlocated(key);
        }
        if let Err(e) = bus.commit_with(vec![event.into()], |c, _, _| settlement.commit(c)) {
            tracing::error!(sessionID = key, error = %e, "Failed to publish Session execution lifecycle");
            return;
        }
        // Best effort: a retained outbox row is recovered on the next restart.
        if let Err(e) = settlement.deliver(app).await {
            tracing::error!(sessionID = key, error = %e, "Subagent report delivery failed");
        }
    }
}
