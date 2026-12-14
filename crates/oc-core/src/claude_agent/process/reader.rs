//! Reading the CLI's stdout: run bookkeeping, the end-of-run ceiling, and control-request handlers.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::io::AsyncBufReadExt;
use tokio::sync::mpsc;

use super::{Delivered, Exit, ProcessIo, Query, RUN_END_CEILING, exit_error};
use crate::claude_agent::js;
use crate::claude_agent::process::tools::{McpReply, PendingTools, ToolServer};

impl Query {
    pub(super) fn cleanup(&self, error: Option<String>) {
        if self.cleaned.swap(true, Ordering::SeqCst) {
            return;
        }
        let reason = error.unwrap_or_else(|| "Query closed before response received".into());
        *self.closed.lock() = Some(reason.clone());
        for (_, responder) in self.pending.lock().drain() {
            let _ = responder.send(Err(reason.clone()));
        }
        self.run_ended.send_replace(true);
    }

    pub(super) fn end_run(&self) {
        self.run_ended.send_replace(true);
        if let Some(ceiling) = self.run.lock().ceiling.take() {
            ceiling.abort();
        }
    }

    pub(super) fn arm_ceiling(self: &Arc<Self>) {
        if *self.run_ended.borrow() || self.cleaned.load(Ordering::SeqCst) {
            return;
        }
        let me = Arc::downgrade(self);
        let task = tokio::spawn(async move {
            tokio::time::sleep(RUN_END_CEILING).await;
            if let Some(me) = me.upgrade() {
                me.end_run();
            }
        });
        if let Some(previous) = self.run.lock().ceiling.replace(task.abort_handle()) {
            previous.abort();
        }
    }

    pub(super) async fn read(
        self: Arc<Self>,
        mut io: ProcessIo,
        handlers: Arc<Handlers>,
        out: mpsc::UnboundedSender<Delivered>,
    ) {
        let mut text = ResultText::default();
        if let Some(stdout) = io.stdout.take() {
            let mut lines = tokio::io::BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if line.trim().is_empty() {
                    continue;
                }
                let Ok(message) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if let Some(message) = self.handle_line(&line, message, &handlers, &mut text) {
                    let _ = out.send(Delivered::Message(message));
                }
            }
        }
        // stdout ended: the process exits (or failed to start).
        let failure = self.exit_failure(io, &text).await;
        for (_, handle) in handlers.inflight.lock().drain() {
            handle.abort();
        }
        self.cleanup(failure.clone());
        let _ = out.send(Delivered::End(failure));
    }

    /// Handles one stdout message. Returns it when it is to be delivered to the consumer.
    fn handle_line(
        self: &Arc<Self>,
        line: &str,
        message: Value,
        handlers: &Arc<Handlers>,
        text: &mut ResultText,
    ) -> Option<Value> {
        let kind = message
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        match kind.as_str() {
            "control_response" => {
                self.answer_pending(&message);
                return None;
            }
            "control_request" => {
                self.spawn_control_request(line, message, handlers);
                return None;
            }
            // The handler keeps running; its answer is still written (as the SDK does).
            "control_cancel_request" => return None,
            "keep_alive" | "transcript_mirror" => return None,
            _ => {}
        }
        let subtype = message
            .get("subtype")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if kind == "result" {
            self.on_result(&message, subtype, text);
        } else if kind == "system" && subtype == "session_state_changed" {
            self.on_session_state_changed(&message);
            if message.get("sdk_host_only") == Some(&Value::Bool(true)) {
                return None;
            }
        } else {
            text.last_error_text = None;
            if kind == "system" && subtype == "init" {
                text.model_less_ended = false;
            } else if kind != "system" || subtype == "compact_boundary" {
                text.error_before_model_less = None;
                text.model_less_ended = false;
            }
        }
        Some(message)
    }

    /// Resolves the pending control request a `control_response` answers.
    fn answer_pending(&self, message: &Value) {
        let response = message.get("response").cloned().unwrap_or(Value::Null);
        let id = response
            .get("request_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if let Some(responder) = self.pending.lock().remove(&id) {
            let result = if response.get("subtype").and_then(Value::as_str) == Some("success") {
                Ok(response.get("response").cloned().unwrap_or(json!({})))
            } else {
                Err(response
                    .get("error")
                    .map(|e| {
                        e.as_str()
                            .map(String::from)
                            .unwrap_or_else(|| js::stringify(e))
                    })
                    .unwrap_or_default())
            };
            let _ = responder.send(result);
        }
    }

    /// Runs a `control_request` handler on its own task and writes its answer back.
    fn spawn_control_request(
        self: &Arc<Self>,
        line: &str,
        message: Value,
        handlers: &Arc<Handlers>,
    ) {
        let me = self.clone();
        let task_handlers = handlers.clone();
        let id = message
            .get("request_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let task = tokio::spawn(async move {
            let request = message.get("request").cloned().unwrap_or(Value::Null);
            let answer = task_handlers.handle(&request).await;
            task_handlers.inflight.lock().remove(&id);
            if me.cleaned.load(Ordering::SeqCst) {
                return;
            }
            match answer {
                Answer::Success(response) => me.write(&json!({ "type": "control_response", "response": { "subtype": "success", "request_id": id, "response": response } })),
                Answer::Error(error) => me.write(&json!({ "type": "control_response", "response": { "subtype": "error", "request_id": id, "error": error } })),
                Answer::Silent => {}
            }
        });
        let id = line_request_id(line);
        handlers.inflight.lock().insert(id, task.abort_handle());
    }

    /// A `result` message: remember its error text and end the run, or wait for the session to go idle.
    fn on_result(self: &Arc<Self>, message: &Value, subtype: &str, text: &mut ResultText) {
        let is_error = message.get("is_error").is_some_and(oc_ai::json::truthy);
        let error_text = if is_error {
            if subtype == "success" {
                message
                    .get("result")
                    .and_then(Value::as_str)
                    .map(String::from)
            } else {
                Some(
                    message
                        .get("errors")
                        .and_then(Value::as_array)
                        .map(|e| {
                            e.iter()
                                .filter_map(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .collect::<Vec<_>>()
                                .join("; ")
                        })
                        .unwrap_or_default(),
                )
            }
        } else {
            None
        };
        text.last_error_text = error_text.filter(|t| !t.is_empty());
        text.model_less_ended = subtype == "success"
            && !is_error
            && message.get("num_turns").and_then(Value::as_f64) == Some(0.0)
            && message.get("result").and_then(Value::as_str) == Some("");
        if !text.model_less_ended {
            text.error_before_model_less = text.last_error_text.clone();
        }
        let state = {
            let mut run = self.run.lock();
            run.result_received = true;
            run.session_state.clone()
        };
        if state.as_deref().is_none_or(|s| s == "idle") || !self.bidirectional {
            self.end_run();
        } else {
            self.arm_ceiling();
        }
    }

    /// A `session_state_changed` message: `idle` ends the run once a result arrived; anything else restarts it.
    fn on_session_state_changed(self: &Arc<Self>, message: &Value) {
        let state = message
            .get("state")
            .and_then(Value::as_str)
            .map(String::from);
        let received = {
            let mut run = self.run.lock();
            run.session_state = state.clone();
            run.result_received
        };
        if state.as_deref() == Some("idle") {
            if received {
                self.end_run();
            }
        } else {
            self.run_ended.send_replace(false);
            if state.as_deref() != Some("requires_action") && received {
                self.arm_ceiling();
            } else if let Some(ceiling) = self.run.lock().ceiling.take() {
                ceiling.abort();
            }
        }
    }

    /// Why the run ended, once stdout closed: a spawn error or the process's exit, worded by the last error result.
    async fn exit_failure(&self, io: ProcessIo, text: &ResultText) -> Option<String> {
        let failure = if let Some(error) = io.spawn_error {
            Some(error)
        } else {
            let mut exit = io.exit.clone();
            let exit = loop {
                if let Some(exit) = *exit.borrow_and_update() {
                    break exit;
                }
                if exit.changed().await.is_err() {
                    break Exit::Code(0);
                }
            };
            if self.cleaned.load(Ordering::SeqCst) {
                None
            } else {
                exit_error(exit, &io.stderr_tail.lock())
            }
        };
        failure.map(|error| {
            let text = text.last_error_text.clone().or_else(|| {
                if text.model_less_ended {
                    text.error_before_model_less.clone()
                } else {
                    None
                }
            });
            match text {
                Some(text) => format!("Claude Code returned an error result: {text}"),
                None => error,
            }
        })
    }
}

/// The error text of the last `result` message, to word the failure when the process exits.
#[derive(Default)]
struct ResultText {
    last_error_text: Option<String>,
    model_less_ended: bool,
    error_before_model_less: Option<String>,
}

pub(super) fn line_request_id(line: &str) -> String {
    serde_json::from_str::<Value>(line)
        .ok()
        .and_then(|v| {
            v.get("request_id")
                .and_then(Value::as_str)
                .map(String::from)
        })
        .unwrap_or_default()
}

pub(super) enum Answer {
    Success(Value),
    Error(String),
    Silent,
}

/// Claude's control requests (`processControlRequest`).
pub(super) struct Handlers {
    pub(super) pending: Option<Arc<PendingTools>>,
    pub(super) server: Option<Arc<ToolServer>>,
    pub(super) inflight: Mutex<HashMap<String, tokio::task::AbortHandle>>,
}

pub(super) const REMOTE_SUBTYPES: [&str; 4] = [
    "remote_tool_call",
    "remote_plumbing_call",
    "remote_tools_probe",
    "remote_tools_reannounce",
];

impl Handlers {
    pub(super) async fn handle(&self, request: &Value) -> Answer {
        let subtype = request
            .get("subtype")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if REMOTE_SUBTYPES.contains(&subtype) {
            return Answer::Silent;
        }
        match subtype {
            "can_use_tool" => Answer::Error("canUseTool callback is not provided.".into()),
            "hook_callback" => {
                let id = request
                    .get("callback_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let input = request.get("input").cloned().unwrap_or(Value::Null);
                let Some(pending) = self
                    .pending
                    .as_ref()
                    .filter(|_| id == "hook_0" || id == "hook_1")
                else {
                    return Answer::Error(format!("No hook callback found for ID: {id}"));
                };
                let event = input
                    .get("hook_event_name")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let tool_use_id = input
                    .get("tool_use_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if id == "hook_0" {
                    if event == "PreToolUse" {
                        let name = input
                            .get("tool_name")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        if let Err(error) = pending.before(tool_use_id, name) {
                            return Answer::Error(error);
                        }
                    }
                    return Answer::Success(json!({}));
                }
                if event != "PostToolUse" {
                    return Answer::Success(json!({}));
                }
                match pending.after(tool_use_id) {
                    Some(replacement) => Answer::Success(
                        json!({ "hookSpecificOutput": { "hookEventName": "PostToolUse", "updatedMCPToolOutput": replacement } }),
                    ),
                    None => Answer::Success(json!({})),
                }
            }
            "mcp_message" => {
                let name = request
                    .get("server_name")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let Some(server) = self.server.as_ref().filter(|_| name == "opencode") else {
                    return Answer::Error(format!("SDK MCP server not found: {name}"));
                };
                let message = request.get("message").cloned().unwrap_or(Value::Null);
                let is_request = message.get("method").is_some()
                    && message.get("id").is_some_and(|id| !id.is_null());
                if !is_request {
                    server.notification(&message);
                    return Answer::Success(
                        json!({ "mcp_response": { "jsonrpc": "2.0", "result": {}, "id": 0 } }),
                    );
                }
                match server.request(&message).await {
                    McpReply::Response(response) => {
                        Answer::Success(json!({ "mcp_response": response }))
                    }
                    McpReply::Silent => Answer::Silent,
                }
            }
            "elicitation" => Answer::Success(json!({ "action": "decline" })),
            "request_user_dialog" => Answer::Silent,
            "oauth_token_refresh" => {
                Answer::Error("getOAuthToken callback is not provided.".into())
            }
            "host_auth_token_refresh" => {
                Answer::Error("getHostAuthToken callback is not provided.".into())
            }
            "remote_control_work_secret" => {
                Answer::Error("refreshWorkSecret callback is not provided.".into())
            }
            other => Answer::Error(format!("Unsupported control request subtype: {other}")),
        }
    }
}
