//! The run lifecycle: admitting → running → settling → waiting for this prompt's jobs, and cancelling it.

use std::sync::Arc;

use futures::FutureExt;
use serde_json::{Value, json};

use super::target::{Phase, interrupt};
use super::{Admission, GLOBAL_FORM_SESSION_ID, Projected, Shared, only_uncancellable};
use crate::client::{ClientError, EventStream, Req};

impl Shared {
    /// admitting → running → settling → waiting for this prompt's jobs. `None` when the run was stopped first.
    pub(super) async fn lifecycle(
        self: Arc<Self>,
        stream: EventStream,
    ) -> Result<Option<Projected>, String> {
        self.switch_agent_and_model().await?;
        if crate::signals::received().is_some() {
            return Ok(None);
        }
        self.start_consumer(stream);
        self.admit_prompt().await?;
        self.answer_open_asks().await?;
        self.wait_until_settled().await
    }

    async fn switch_agent_and_model(&self) -> Result<(), String> {
        let client = self.p.client.clone();
        let sid = self.p.session_id.clone();
        if let Some(agent) = &self.p.agent {
            client
                .call(
                    "session.switchAgent",
                    Req::new()
                        .path("sessionID", &sid)
                        .body(json!({"agent": agent})),
                )
                .await
                .map_err(|e| e.to_string())?;
        }
        if let Some(model) = &self.p.model {
            client
                .call(
                    "session.switchModel",
                    Req::new()
                        .path("sessionID", &sid)
                        .body(json!({"model": model})),
                )
                .await
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Consumes the event stream on a tracked task; a failed stream rejects whatever wait is pending.
    fn start_consumer(self: &Arc<Self>, stream: EventStream) {
        {
            let me = self.clone();
            self.track(tokio::spawn(async move {
                if let Err(e) = me.clone().consume(stream).await {
                    me.ended.send_modify(|s| s.error = Some(e));
                }
            }));
        }
    }

    /// Sends the prompt and waits for its admission.
    async fn admit_prompt(&self) -> Result<(), String> {
        let client = self.p.client.clone();
        let sid = self.p.session_id.clone();
        let body = json!({"id": self.message_id, "text": self.p.message, "files": self.p.files, "delivery": "steer"});
        let admission: Admission = {
            let client = client.clone();
            let sid = sid.clone();
            async move {
                client
                    .call(
                        "session.prompt",
                        Req::new().path("sessionID", &sid).body(body),
                    )
                    .await
                    .map(|v| v.get("data").cloned().unwrap_or(Value::Null))
                    .map_err(|e| e.to_string())
            }
            .boxed()
            .shared()
        };
        *self.admission.lock() = Some(admission.clone());
        admission.await?;
        Ok(())
    }

    /// Replies to the permissions and cancels the forms the run left open.
    async fn answer_open_asks(&self) -> Result<(), String> {
        let client = self.p.client.clone();
        let sid = self.p.session_id.clone();
        let (permissions, forms, globals) = tokio::join!(
            client.call(
                "session.permission.list",
                Req::new().path("sessionID", &sid)
            ),
            client.call("session.form.list", Req::new().path("sessionID", &sid)),
            async {
                if self.p.standalone {
                    client
                        .call("form.list", Req::new().location(&self.p.directory))
                        .await
                        .ok()
                } else {
                    None
                }
            },
        );
        let list = |v: Result<Value, ClientError>| {
            v.ok()
                .and_then(|v| v.get("data").and_then(Value::as_array).cloned())
                .unwrap_or_default()
        };
        let mut cancels = list(forms);
        if let Some(globals) = &globals {
            let location = globals.get("location");
            for form in globals
                .get("data")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
            {
                // Only the global forms of this run's location (`ownsForm(...) === true`).
                if form.get("sessionID").and_then(Value::as_str) == Some(GLOBAL_FORM_SESSION_ID)
                    && self.owns_form(&form, location).await
                {
                    cancels.push(form);
                }
            }
        }
        let permissions = list(permissions);
        let (_, cancelled) = tokio::join!(
            futures::future::join_all(permissions.iter().map(|p| self.reply_permission(p))),
            futures::future::join_all(cancels.iter().map(|f| self.cancel_form(f))),
        );
        cancelled.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(())
    }

    /// Waits for the session to go idle, showing background jobs the prompt still waits on.
    async fn wait_until_settled(&self) -> Result<Option<Projected>, String> {
        let client = self.p.client.clone();
        let sid = self.p.session_id.clone();
        let mut waited = false;
        let mut shown = 0usize;
        loop {
            let generation = self.generation();
            client
                .call(
                    "experimental.session.wait",
                    Req::new().path("sessionID", &sid),
                )
                .await
                .map_err(|e| e.to_string())?;
            if crate::signals::received().is_some() {
                return Ok(None);
            }
            let (found, messages) = self.projected().await?;
            let (failure, outcomes) = {
                let st = self.state.lock();
                (st.failure.is_some(), !st.outcomes.is_empty())
            };
            if failure
                || outcomes
                || messages
                    .iter()
                    .any(|m| m.get("type").and_then(Value::as_str) == Some("idle"))
            {
                let pending = if failure {
                    None
                } else {
                    self.background().await?
                };
                let Some(pending) = pending else {
                    return Ok(Some(Projected {
                        found,
                        messages,
                        background: waited,
                    }));
                };
                if !pending.is_empty() && pending.len() != shown {
                    self.waiting(&pending);
                }
                if !pending.is_empty() {
                    shown = pending.len();
                }
                waited = true;
            }
            self.ended(generation).await?;
        }
    }

    /// cancelling: a wake can still start after the interrupt (the notice each cancelled job queues), so the
    /// consumer interrupts every execution that delivers input until the tree is quiet.
    pub(super) async fn cancel(&self) -> Result<(), String> {
        self.state.lock().phase = Phase::Cancelling;
        let admission = self.admission.lock().clone();
        let Some(admission) = admission else {
            return Ok(());
        };
        if admission.await.is_err() {
            return Ok(());
        }
        let client = &self.p.client;
        let sid = &self.p.session_id;
        if !self.state.lock().promoted {
            let _ = client
                .call(
                    "session.inbox.cancel",
                    Req::new()
                        .path("sessionID", sid)
                        .path("inboxID", &self.message_id),
                )
                .await;
        }
        let running = self.background().await.ok().flatten().unwrap_or_default();
        let jobs = running.iter().map(|job| async move {
            match job.get("kind").and_then(Value::as_str) {
                Some("shell") => {
                    let id = job.get("shellID").and_then(Value::as_str).unwrap_or("");
                    let _ = client
                        .call(
                            "shell.remove",
                            Req::new().path("id", id).location(&self.p.directory),
                        )
                        .await;
                }
                Some("subagent") => {
                    let child = job
                        .get("childSessionID")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let _ = client
                        .call("session.interrupt", Req::new().path("sessionID", child))
                        .await;
                }
                _ => {}
            }
        });
        tokio::join!(
            interrupt(client.clone(), sid.clone()),
            futures::future::join_all(jobs)
        );
        loop {
            let generation = self.generation();
            client
                .call(
                    "experimental.session.wait",
                    Req::new().path("sessionID", sid),
                )
                .await
                .map_err(|e| e.to_string())?;
            let pending = self.background().await?;
            match pending {
                None => return Ok(()),
                Some(p) if only_uncancellable(&p) => return Ok(()),
                _ => {}
            }
            self.ended(generation).await?;
        }
    }

    /// Quietly cancel any persistent shell jobs started by this run when `opencode run` exits (#71528).
    /// Errors are ignored so exit cleanup stays silent.
    pub(super) async fn quiet_cancel_shells(&self) {
        let Some(admission) = self.admission.lock().clone() else {
            return;
        };
        let Ok(admitted) = admission.await else {
            return;
        };
        let Some(since) = admitted.pointer("/time/created").and_then(Value::as_f64) else {
            return;
        };
        let client = &self.p.client;
        let Ok(v) = client
            .call(
                "experimental.job.list",
                Req::new()
                    .query("sessionID", json!(self.p.session_id))
                    .query("descendants", json!(true)),
            )
            .await
        else {
            return;
        };
        let jobs = v
            .get("data")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let shell_ids = persistent_shell_ids(jobs, since);
        futures::future::join_all(shell_ids.into_iter().map(|id| async move {
            let _ = client
                .call(
                    "shell.remove",
                    Req::new().path("id", &id).location(&self.p.directory),
                )
                .await;
        }))
        .await;
    }
}

/// Extract IDs of running persistent shell jobs started at or after `since` (#71528).
pub(super) fn persistent_shell_ids(jobs: &[Value], since: f64) -> Vec<String> {
    jobs.iter()
        .filter(|j| {
            j.get("kind").and_then(Value::as_str) == Some("shell")
                && j.get("status").and_then(Value::as_str) == Some("running")
                && j.pointer("/time/started")
                    .and_then(Value::as_f64)
                    .is_some_and(|t| t >= since)
        })
        .filter_map(|j| j.get("shellID").and_then(Value::as_str).map(String::from))
        .filter(|id| !id.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::persistent_shell_ids;
    use serde_json::json;

    #[test]
    fn persistent_shell_ids_filters_running_shells_since_prompt() {
        let jobs = vec![
            json!({"kind": "shell", "status": "running", "shellID": "sh_new", "time": {"started": 100}}),
            json!({"kind": "shell", "status": "running", "shellID": "sh_old", "time": {"started": 50}}),
            json!({"kind": "shell", "status": "completed", "shellID": "sh_done", "time": {"started": 120}}),
            json!({"kind": "subagent", "status": "running", "childSessionID": "ses_1", "time": {"started": 130}}),
            json!({"kind": "shell", "status": "running", "shellID": "", "time": {"started": 140}}),
        ];
        assert_eq!(persistent_shell_ids(&jobs, 100.0), vec!["sh_new"]);
    }
}
