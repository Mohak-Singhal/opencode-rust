//! The `run` event consumer: following the event stream for one generation and tracking the tasks it
//! spawns.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use futures::FutureExt;
use serde_json::Value;

use super::target::{Phase, interrupt};
use super::{Shared, terminal_outcome};
use crate::client::EventStream;

impl Shared {
    pub(super) fn bump(&self) {
        self.ended.send_modify(|e| e.generation += 1);
    }

    /// A task stopped once the run is over (see `tasks`).
    pub(super) fn track<T: Send + 'static>(&self, task: tokio::task::JoinHandle<T>) {
        self.tasks
            .lock()
            .push((task.abort_handle(), task.map(|_| ()).boxed()));
    }

    /// `controller.abort()`: stop reading events, and drop whatever request a cancelled lifecycle still has open.
    pub(super) async fn stop_tasks(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let tasks = std::mem::take(&mut *self.tasks.lock());
        for (abort, _) in &tasks {
            abort.abort();
        }
        // The aborted tasks have dropped their connections once they are joined.
        futures::future::join_all(tasks.into_iter().map(|(_, joined)| joined)).await;
    }

    /// Wait until the deferred captured at `generation` settles.
    pub(super) async fn ended(&self, generation: u64) -> Result<(), String> {
        let mut rx = self.ended.subscribe();
        loop {
            {
                let e = rx.borrow_and_update();
                if e.generation > generation {
                    return Ok(());
                }
                if let Some(err) = &e.error {
                    return Err(err.clone());
                }
            }
            if rx.changed().await.is_err() {
                return std::future::pending().await;
            }
        }
    }

    pub(super) fn generation(&self) -> u64 {
        self.ended.borrow().generation
    }

    pub(super) async fn consume(self: Arc<Self>, mut stream: EventStream) -> Result<(), String> {
        loop {
            let event = match stream.next().await {
                Some(Ok(e)) => e,
                Some(Err(e)) => {
                    if self.closed.load(Ordering::SeqCst) {
                        return Ok(());
                    }
                    return Err(e.to_string());
                }
                None => {
                    if self.closed.load(Ordering::SeqCst) {
                        return Ok(());
                    }
                    return Err("Event stream disconnected during prompt execution".into());
                }
            };
            let ty = event
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let data = event.get("data").cloned().unwrap_or(Value::Null);
            if ty == "permission.asked" {
                if self
                    .owns(data.get("sessionID").and_then(Value::as_str).unwrap_or(""))
                    .await
                {
                    self.reply_permission(&data).await;
                }
                continue;
            }
            if ty == "form.created" {
                let form = data.get("form").cloned().unwrap_or(Value::Null);
                if self.owns_form(&form, event.get("location")).await {
                    self.cancel_form(&form).await?;
                }
                continue;
            }
            let Some(session_id) = data.get("sessionID") else {
                continue;
            };
            let session_id = session_id.as_str().unwrap_or("").to_string();
            let terminal = terminal_outcome(&event);
            let (jobs, phase) = {
                let st = self.state.lock();
                (st.job_sessions.contains(&session_id), st.phase)
            };
            if jobs {
                // Upstream interrupts on `session.execution.started`. An interrupt that lands before the wake has
                // delivered the notice that rang it claims that wake and parks the notice in the inbox with nothing
                // left to deliver it, so the cancel would wait for an end that never comes (until the shutdown
                // deadline). On upstream's single-threaded server the interrupt rarely gets in before delivery; here
                // the request is handled in parallel with the wake and often does, so the execution is interrupted
                // once it delivered its input or started a step, and input queued meanwhile is resumed (see
                // `interrupt`).
                if phase == Phase::Cancelling
                    && (ty == "session.inbox.delivered" || ty == "session.step.started")
                {
                    tokio::spawn(interrupt(self.p.client.clone(), session_id.clone()));
                }
                if terminal.is_some() {
                    self.bump();
                }
            }
            if session_id != self.p.session_id {
                continue;
            }
            let render = {
                let mut st = self.state.lock();
                if ty == "session.inbox.delivered"
                    && data.get("inboxID").and_then(Value::as_str) == Some(self.message_id.as_str())
                {
                    st.promoted = true;
                }
                // A busy period that ends before this prompt is delivered leaves the prompt queued for good.
                if let Some(t) = &terminal {
                    if !st.promoted && t.error.is_some() && st.failure.is_none() {
                        st.failure = t.error.clone();
                    }
                    if st.promoted {
                        st.outcomes.push(t.clone());
                    }
                }
                st.promoted && st.phase == Phase::Running
            };
            if render {
                self.event(&event).await;
            }
        }
    }
}
