//! `Shared` basics: JSON event output, session and form ownership, permission replies, form
//! cancelling and settling the event stream.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde_json::{Map, Value, json};

use super::target::Phase;
use super::{
    Format, GLOBAL_FORM_SESSION_ID, PERMISSION_REJECTED_FEEDBACK, QUESTION_CANCELLED_FEEDBACK,
    Shared, final_error, ui,
};
use crate::client::{EventStream, Req};
use crate::term::{EOL, write_stdout};

impl Shared {
    pub(super) fn emit(&self, ty: &str, timestamp: i64, data: Vec<(&str, Value)>) -> bool {
        if self.p.format != Format::Json {
            return false;
        }
        let mut o = Map::new();
        o.insert("type".into(), json!(ty));
        o.insert("timestamp".into(), json!(timestamp));
        o.insert("sessionID".into(), json!(self.p.session_id));
        for (k, v) in data {
            o.insert(k.into(), v);
        }
        write_stdout(&format!("{}{EOL}", Value::Object(o)));
        true
    }

    pub(super) fn block(line: &str) {
        ui::empty();
        ui::println(&[line]);
        ui::empty();
    }

    // ---- ownership, permissions and forms ---------------------------------------------------------------

    /// `ownsSession`: this run's session and its descendants (subagents' asks belong to the run too).
    pub(super) async fn owns(&self, session_id: &str) -> bool {
        let mut chain = vec![];
        let mut current = session_id.to_string();
        let result = loop {
            if current == self.p.session_id {
                break true;
            }
            if let Some(v) = self.state.lock().owned.get(&current).copied() {
                break v;
            }
            chain.push(current.clone());
            match self
                .p
                .client
                .call("session.get", Req::new().path("sessionID", &current))
                .await
            {
                Ok(v) => match v.pointer("/data/parentID").and_then(Value::as_str) {
                    Some(parent) => current = parent.to_string(),
                    None => break false,
                },
                Err(_) => break false,
            }
        };
        let mut st = self.state.lock();
        for c in chain {
            st.owned.insert(c, result);
        }
        result
    }

    /// `ownsForm`: MCP elicitations belong to the "global" sentinel rather than a session; on a shared server they
    /// may belong to another client.
    pub(super) async fn owns_form(&self, form: &Value, location: Option<&Value>) -> bool {
        let session = form.get("sessionID").and_then(Value::as_str).unwrap_or("");
        if session == GLOBAL_FORM_SESSION_ID {
            return self.p.standalone
                && location
                    .and_then(|l| l.get("directory"))
                    .and_then(Value::as_str)
                    == Some(self.p.directory.as_str());
        }
        self.owns(session).await
    }

    pub(super) async fn reply_permission(&self, request: &Value) {
        let action = request.get("action").and_then(Value::as_str).unwrap_or("");
        let resources: Vec<&str> = request
            .get("resources")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if !self.p.auto {
            ui::println(&[
                &format!("{}!", ui::TEXT_WARNING_BOLD),
                &format!(
                    "{}permission requested: {action} ({}); auto-rejecting",
                    ui::TEXT_NORMAL,
                    resources.join(", ")
                ),
            ]);
        }
        let body = if self.p.auto {
            json!({"decision": "once"})
        } else {
            json!({"decision": "reject", "message": PERMISSION_REJECTED_FEEDBACK})
        };
        let _ = self
            .p
            .client
            .call(
                "session.permission.reply",
                Req::new()
                    .path(
                        "sessionID",
                        request
                            .get("sessionID")
                            .and_then(Value::as_str)
                            .unwrap_or(""),
                    )
                    .path(
                        "requestID",
                        request.get("id").and_then(Value::as_str).unwrap_or(""),
                    )
                    .body(body),
            )
            .await;
    }

    /// `cancelForm`: a cancelled question lets the model continue; any other input request fails the run.
    pub(super) async fn cancel_form(&self, form: &Value) -> Result<(), String> {
        let question = form.pointer("/metadata/kind").and_then(Value::as_str) == Some("question");
        let session = form.get("sessionID").and_then(Value::as_str).unwrap_or("");
        let mut req = Req::new().path("sessionID", session).path(
            "formID",
            form.get("id").and_then(Value::as_str).unwrap_or(""),
        );
        if question {
            req = req.query("message", json!(QUESTION_CANCELLED_FEEDBACK));
        }
        // A global form is found through its location.
        if session == GLOBAL_FORM_SESSION_ID {
            req = req.header(
                "x-opencode-directory",
                crate::client::encode_component(&self.p.directory),
            );
        }
        if let Err(e) = self.p.client.call("session.form.cancel", req).await
            && e.tag() != Some("FormAlreadySettledError")
        {
            return Err(e.to_string());
        }
        if !question {
            let title = match form.get("title") {
                Some(Value::String(s)) => s.clone(),
                Some(v) => v.to_string(),
                None => "undefined".into(),
            };
            let mut st = self.state.lock();
            if st.failure.is_none() {
                st.failure = Some(
                    json!({"type": "unknown", "message": format!("Cancelled a request for input this run cannot answer: {title}")}),
                );
            }
        }
        Ok(())
    }
}

impl Shared {
    pub(super) async fn settle(self: Arc<Self>, stream: EventStream) -> Result<(), String> {
        let mut running = tokio::spawn(self.clone().lifecycle(stream));
        let settled = tokio::select! {
            r = &mut running => match r {
                Ok(r) => r?,
                Err(e) => return Err(e.to_string()),
            },
            _ = crate::signals::stopped() => None,
        };
        let Some(settled) = settled else {
            // The lifecycle is left to itself (`running.catch(() => {})`) until the run is over.
            self.track(running);
            // Requests failing during or after cancellation (e.g. the private server shutting down) are ignored.
            let _ = self.cancel().await;
            return Ok(());
        };
        self.state.lock().phase = Phase::Settled;
        self.reconcile(&settled.messages).await;
        // Quiet-cancel any persistent shells started by this run before exiting (#71528).
        self.quiet_cancel_shells().await;
        let error = {
            let st = self.state.lock();
            final_error(&settled, st.failure.as_ref(), &st.outcomes)
        };
        if let Some(error) = error {
            self.p.exit.store(1, Ordering::SeqCst);
            self.error(&error);
        }
        Ok(())
    }
}
