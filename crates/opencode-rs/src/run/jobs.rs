//! The background jobs a prompt started: which are still pending and how they are projected.

use serde_json::{Value, json};

use super::Shared;
use crate::client::{ClientError, Req};

impl Shared {
    /// The jobs this prompt started (older ones belong to someone else), or `[]` while one of their wakes is
    /// queued or running; `None` once nothing is left. Work moves job → inbox → active, so reading in that order
    /// can't miss it.
    pub(super) async fn background(&self) -> Result<Option<Vec<Value>>, String> {
        let admission = self.admission.lock().clone();
        let Some(admission) = admission else {
            return Ok(None);
        };
        let admitted = admission.await?;
        let Some(since) = admitted.pointer("/time/created").and_then(Value::as_f64) else {
            return Ok(None);
        };
        let client = &self.p.client;
        let jobs = match client
            .call(
                "experimental.job.list",
                Req::new()
                    .query("sessionID", json!(self.p.session_id))
                    .query("descendants", json!(true)),
            )
            .await
        {
            Ok(v) => v
                .get("data")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            // Servers older than the job list endpoint answer 404 with no JSON body; they have no jobs to report.
            Err(ClientError::Client {
                reason: "UnsupportedContentType",
                ..
            }) => vec![],
            Err(ClientError::Client {
                reason: "UnexpectedStatus",
                status: Some(404),
                ..
            }) => vec![],
            Err(e) => return Err(e.to_string()),
        };
        let running: Vec<Value> = jobs
            .into_iter()
            .filter(|j| {
                j.pointer("/time/started")
                    .and_then(Value::as_f64)
                    .is_some_and(|t| t >= since)
            })
            .collect();
        let sessions = {
            let mut st = self.state.lock();
            for job in &running {
                if let Some(s) = job.get("sessionID").and_then(Value::as_str) {
                    st.job_sessions.insert(s.to_string());
                }
                if job.get("kind").and_then(Value::as_str) == Some("subagent")
                    && let Some(s) = job.get("childSessionID").and_then(Value::as_str)
                {
                    st.job_sessions.insert(s.to_string());
                }
            }
            st.job_sessions.iter().cloned().collect::<Vec<_>>()
        };
        if !running.is_empty() {
            return Ok(Some(running));
        }
        let inboxes = futures::future::join_all(
            sessions
                .iter()
                .map(|sid| client.call("session.inbox.list", Req::new().path("sessionID", sid))),
        )
        .await;
        let mut busy = false;
        for inbox in inboxes {
            let inbox = inbox.map_err(|e| e.to_string())?;
            busy |= inbox
                .get("data")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty());
        }
        if busy {
            return Ok(Some(running));
        }
        let active = client
            .call("session.active", Req::new())
            .await
            .map_err(|e| e.to_string())?;
        for sid in active
            .get("data")
            .and_then(Value::as_object)
            .map(|o| o.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default()
        {
            if self.owns(&sid).await {
                return Ok(Some(running));
            }
        }
        Ok(None)
    }

    pub(super) async fn projected(&self) -> Result<(bool, Vec<Value>), String> {
        let mut messages = vec![];
        let mut cursor: Option<String> = None;
        loop {
            let mut req = Req::new()
                .path("sessionID", &self.p.session_id)
                .query("limit", json!(200));
            req = match &cursor {
                Some(c) => req.query("cursor", json!(c)),
                None => req.query("order", json!("desc")),
            };
            let page = self
                .p
                .client
                .call("session.message.list", req)
                .await
                .map_err(|e| e.to_string())?;
            for m in page
                .get("data")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
            {
                if m.get("id").and_then(Value::as_str) == Some(self.message_id.as_str()) {
                    messages.reverse();
                    return Ok((true, messages));
                }
                messages.push(m);
            }
            match page.pointer("/cursor/next").and_then(Value::as_str) {
                Some(n) => cursor = Some(n.to_string()),
                None => return Ok((false, vec![])),
            }
        }
    }
}
