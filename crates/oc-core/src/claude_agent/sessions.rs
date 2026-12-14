//! The process-wide session registry (`claude/sessions.ts`): one entry per OpenCode session (plus
//! temporary entries for side calls), each with a lock, its live `claude` and its saved record. A
//! request prepares (sync decision, restart, branch, parked tool results) and runs one turn.

mod entry;
mod isolation;
mod ports;
mod prepare;
mod request;
mod turn;

use super::sync;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

use self::entry::{Active, Entry, arm_idle, stop};
pub use self::isolation::{ISOLATION_ENV, ISOLATION_REMOVED, base_env};
pub use self::ports::{Context, EmitFn, Fork, Io, Reporter, Storage};
use self::prepare::get_record;
pub use self::request::Request;
use self::request::config_dir;
pub use self::turn::is_cancelled;
use self::turn::turn;

pub const HANDOVER: Duration = Duration::from_millis(10_000);
pub const IDLE: Duration = Duration::from_millis(5 * 60_000);
const START: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct Registry {
    entries: Mutex<HashMap<String, Arc<Entry>>>,
    temporary: Mutex<Vec<Arc<Entry>>>,
    owners: Mutex<usize>,
    handover: Mutex<Option<tokio::task::AbortHandle>>,
}

/// The cancellation of a run (not an error anyone sees).
pub(crate) const CANCELLED: &str = "Claude Agent request cancelled";

fn records_key(session_id: &str) -> String {
    format!("sessions/{session_id}")
}

impl Registry {
    pub fn new() -> Arc<Registry> {
        Arc::new(Registry::default())
    }

    /// A location's plugin started (`attach`): a pending handover is cancelled.
    pub fn attach(&self) {
        *self.owners.lock() += 1;
        if let Some(handover) = self.handover.lock().take() {
            handover.abort();
        }
    }

    /// A location's plugin stopped. When the last one goes, entries close after [`HANDOVER`] unless a
    /// new owner attaches (a reload hands live processes and parked tool handlers over).
    pub fn detach(self: &Arc<Self>) {
        let mut owners = self.owners.lock();
        *owners = owners.saturating_sub(1);
        if *owners != 0 || (self.entries.lock().is_empty() && self.temporary.lock().is_empty()) {
            return;
        }
        let me = self.clone();
        let task = tokio::spawn(async move {
            tokio::time::sleep(HANDOVER).await;
            me.close_entries().await;
        });
        *self.handover.lock() = Some(task.abort_handle());
    }

    /// Closes every entry now (opencode is exiting).
    pub async fn close(&self) {
        if let Some(handover) = self.handover.lock().take() {
            handover.abort();
        }
        self.close_entries().await;
    }

    /// `session.deleted`: cancel any active turn, stop the Claude process, and remove its transcript and checkpoint.
    pub async fn remove(&self, ctx: &Context, session_id: &str) {
        let account = ctx
            .storage
            .get(&format!("accounts/{session_id}"))
            .await
            .and_then(|value| value.as_str().map(str::to_string));
        let Some(entry) = self.entries.lock().remove(session_id) else {
            if let Some(record) = get_record(ctx, session_id, account.as_deref()).await
                && let Err(error) = ctx
                    .io
                    .remove(&record.claude_session_id, account.as_deref())
                    .await
            {
                tracing::warn!(%error, session_id, "failed to remove a deleted Claude transcript");
            }
            ctx.storage.remove(&records_key(session_id)).await;
            ctx.storage
                .remove_prefix(&format!("{}:", records_key(session_id)))
                .await;
            return;
        };
        let active = entry
            .data
            .lock()
            .active
            .as_ref()
            .map(|a| (a.cancel.clone(), a.done.clone()));
        if let Some((cancel, mut done)) = active {
            cancel.cancel();
            while !*done.borrow_and_update() {
                if done.changed().await.is_err() {
                    break;
                }
            }
        }
        if let Some(idle) = entry.data.lock().idle.take() {
            idle.abort();
        }
        let _guard = entry.lock.lock().await;
        let (record, config_dir) = {
            let data = entry.data.lock();
            (
                data.record.clone(),
                data.config_dir.clone().or(account.clone()),
            )
        };
        stop(&entry).await;
        let record = match record {
            Some(record) => Some(record),
            None => get_record(ctx, session_id, account.as_deref()).await,
        };
        if let Some(record) = record
            && let Err(error) = ctx
                .io
                .remove(&record.claude_session_id, config_dir.as_deref())
                .await
        {
            tracing::warn!(%error, session_id, "failed to remove a deleted Claude transcript");
        }
        ctx.storage.remove(&records_key(session_id)).await;
        ctx.storage
            .remove_prefix(&format!("{}:", records_key(session_id)))
            .await;
    }

    async fn close_entries(&self) {
        let entries: Vec<Arc<Entry>> = self
            .entries
            .lock()
            .values()
            .cloned()
            .chain(self.temporary.lock().iter().cloned())
            .collect();
        for entry in entries {
            let active = entry
                .data
                .lock()
                .active
                .as_ref()
                .map(|a| (a.cancel.clone(), a.done.clone()));
            if let Some((cancel, mut done)) = active {
                cancel.cancel();
                while !*done.borrow_and_update() {
                    if done.changed().await.is_err() {
                        break;
                    }
                }
            }
            // The active turn's finalizer can install a new idle timer.
            if let Some(idle) = entry.data.lock().idle.take() {
                idle.abort();
            }
            let _guard = entry.lock.lock().await;
            stop(&entry).await;
        }
        self.entries.lock().clear();
    }

    fn entry_for(&self, request: &Request) -> Arc<Entry> {
        if let Some(id) = &request.session_id {
            return self
                .entries
                .lock()
                .entry(id.clone())
                .or_insert_with(Entry::new)
                .clone();
        }
        let entry = Entry::new();
        self.temporary.lock().push(entry.clone());
        entry
    }

    /// OpenCode stopped running the session, so a turn still waiting for tool results will not get them.
    pub fn idle(self: &Arc<Self>, session_id: &str) {
        let Some(entry) = self.entries.lock().get(session_id).cloned() else {
            return;
        };
        let waiting = entry.process().is_some_and(|p| p.waiting.lock().is_some());
        if !waiting || entry.data.lock().active.is_some() {
            return;
        }
        arm_idle(&entry);
    }

    /// `ClaudeSessions.run`: one model call. `cancel` interrupts it (the turn is drained and saved).
    pub async fn run(
        self: &Arc<Self>,
        ctx: &Context,
        mut request: Request,
        cancel: CancellationToken,
    ) -> Result<(), String> {
        let entry = self.entry_for(&request);
        let _guard = tokio::select! {
            guard = entry.lock.lock() => guard,
            _ = cancel.cancelled() => return Err(CANCELLED.into()),
        };
        let (done_tx, done_rx) = tokio::sync::watch::channel(false);
        {
            let mut data = entry.data.lock();
            if let Some(idle) = data.idle.take() {
                idle.abort();
            }
            data.active = Some(Active {
                cancel: cancel.clone(),
                done: done_rx,
            });
        }
        let result = async {
            let (start, continuation) = self.prepare(ctx, &entry, &request).await?;
            turn(ctx, &entry, &mut request, start, continuation, &cancel).await
        }
        .await;
        self.release(ctx, &entry, &request).await;
        let _ = done_tx.send(true);
        result
    }
}
