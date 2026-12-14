//! `opencode acp` — Agent Client Protocol over stdio (`cli/src/acp/*.ts`, spec 01 §14).
//!
//! Newline-delimited JSON-RPC 2.0 on stdin/stdout, mapped onto the HTTP API of a private
//! standalone server. Implemented: initialize/authenticate, session new/load/list/delete/resume/
//! close/fork/set_config_option/set_mode/prompt, `session/cancel` and `$/cancel_request`,
//! catalog + config options, the event fold (text, reasoning, tools, retries, compaction, child
//! sessions), permission requests, form elicitation, usage updates, history replay, additional
//! directories, MCP registration and the JSON-RPC error mapping.
//! File diffs on permission requests and completed edit/patch calls (`acp/permission.ts`).
//! Child sessions still running when the root turn ends (or is cancelled) are followed in the background after the
//! prompt's response: their child updates and asks keep reaching the client, and so do the root's own turns that
//! their `<subagent>` reports start, until a root turn ends with no child open (`turn.ts` `handoff`/`followChildren`,
//! 2.3.0). The next prompt takes over the follower's children.

use std::collections::{HashMap, HashSet};
use std::io::BufRead;
use std::sync::Arc;
use std::sync::atomic::AtomicI64;
use std::time::Duration;

use oc_util::Global;
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, watch};

use crate::cli::parse::Input;
use crate::client::Client;
use crate::connection::Standalone;

const MAX_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
const AUTH_METHOD_ID: &str = "opencode-login";
const CHILD_UPDATE_METHOD: &str = "opencode/session/child_update";
const DIRECTORIES_KEY: &str = "opencode.acp.additionalDirectories";
const UNSHOWN_QUESTION: &str = "The question couldn't be shown to the user in this client. Continue without an answer: make reasonable assumptions and state them, or ask the user in your reply if you can't proceed.";

// ---------------------------------------------------------------------------------------------
// errors (`acp/error.ts`)

#[derive(Debug, Clone)]
pub struct AcpError {
    pub code: i64,
    pub message: String,
    pub data: Value,
}

impl AcpError {
    fn invalid_params(detail: impl Into<String>, data: Value) -> Self {
        AcpError {
            code: -32602,
            message: format!("Invalid params: {}", detail.into()),
            data,
        }
    }
    fn internal(detail: impl Into<String>, data: Value) -> Self {
        AcpError {
            code: -32603,
            message: format!("Internal error: {}", detail.into()),
            data,
        }
    }
    fn session_not_found(id: &str) -> Self {
        Self::invalid_params(format!("session not found: {id}"), json!({"sessionId": id}))
    }
    fn invalid_request(message: &str, field: Option<&str>) -> Self {
        Self::invalid_params(
            message,
            field.map(|f| json!({"field": f})).unwrap_or(json!({})),
        )
    }
    fn server_unavailable() -> Self {
        Self::internal(
            "OpenCode server is unavailable",
            json!({"errorName": "ServerUnavailable"}),
        )
    }
    fn defect() -> Self {
        tracing::warn!("ACP request failed");
        Self::internal("Internal service failure", json!({"errorName": "Error"}))
    }
    fn service_failure(safe: &str, service: Option<&str>, name: Option<&str>) -> Self {
        let mut data = Map::new();
        if let Some(s) = service {
            data.insert("service".into(), json!(s));
        }
        if let Some(n) = name {
            data.insert("errorName".into(), json!(n));
        }
        Self::internal(safe, Value::Object(data))
    }
    fn auth_required() -> Self {
        AcpError {
            code: -32000,
            message: "Authentication required: provider authentication required".into(),
            data: json!({}),
        }
    }
    fn method_not_found(method: &str) -> Self {
        AcpError {
            code: -32601,
            message: format!("\"Method not found\": {method}"),
            data: json!({"method": method}),
        }
    }
    fn invalid_config(id: &str) -> Self {
        Self::invalid_params(
            format!("unknown config option: {id}"),
            json!({"configId": id}),
        )
    }
    fn invalid_model(provider: &str, model: &str) -> Self {
        Self::invalid_params(
            format!("model not found: {model}"),
            json!({"providerId": provider, "modelId": model}),
        )
    }
    fn invalid_effort(effort: &str) -> Self {
        Self::invalid_params(
            format!("effort not found: {effort}"),
            json!({"effort": effort}),
        )
    }
    fn invalid_mode(mode: &str) -> Self {
        Self::invalid_params(format!("mode not found: {mode}"), json!({"mode": mode}))
    }
    fn reloadable(&self) -> bool {
        self.code == -32602
            && (self.message.contains("model not found")
                || self.message.contains("effort not found")
                || self.message.contains("mode not found"))
    }
}

struct Agent {
    conn: Arc<Conn>,
    client: Client,
    caps: Mutex<Caps>,
    catalogs: tokio::sync::Mutex<HashMap<String, Catalog>>,
    sessions: Mutex<HashMap<String, Attached>>,
    mcp: Mutex<HashMap<String, mcp_state::McpState>>,
    turns: Mutex<HashMap<String, Arc<TurnCtl>>>,
    prompt_requests: Mutex<HashMap<String, String>>,
    /// Sessions `session/new` created that were not prompted yet: clients often open a session and close it
    /// without prompting, and closing removes those instead of keeping an empty session.
    unprompted: Mutex<HashSet<String>>,
    /// Per attached session (`backgrounds`, keyed by the attachment's scope): the children the last turn left, and
    /// the follower still streaming them, which the next prompt takes over.
    backgrounds: Mutex<HashMap<String, Background>>,
    /// Set once a prompt request's response was written (`ACPConnection.Responded`), by request ID.
    responded: Mutex<HashMap<String, watch::Sender<bool>>>,
}

struct Background {
    scope: Arc<watch::Sender<bool>>,
    state: Arc<Mutex<TurnState>>,
    follower: Option<(watch::Sender<bool>, tokio::task::JoinHandle<()>)>,
}

static AFTER: std::sync::LazyLock<Mutex<HashMap<String, (String, Catalog)>>> =
    std::sync::LazyLock::new(Default::default);

fn compaction_update(
    status: &str,
    message_id: &str,
    reason: &Value,
    summary: Option<&str>,
    error: Option<&Value>,
    standard: bool,
) -> Value {
    if !standard {
        let mut marker = json!({"status": status, "messageId": message_id, "reason": reason});
        if status == "failed" {
            marker["error"] = error.cloned().unwrap_or(Value::Null);
        }
        return json!({"sessionUpdate": "session_info_update", "_meta": {"opencode/compaction": marker}});
    }
    match status {
        "started" => {
            json!({"sessionUpdate": "compaction_update", "compactionId": message_id, "status": "in_progress"})
        }
        "completed" => {
            let summary = summary
                .filter(|s| !s.is_empty())
                .map(|s| json!([{"type": "text", "text": s}]))
                .unwrap_or(Value::Null);
            json!({"sessionUpdate": "compaction_update", "compactionId": message_id, "status": "completed", "summary": summary})
        }
        _ => {
            let e = error.cloned().unwrap_or(Value::Null);
            let ty = s(&e, "type");
            if ty == "aborted" || ty == "compaction.interrupted" {
                return json!({"sessionUpdate": "compaction_update", "compactionId": message_id, "status": "cancelled", "summary": null});
            }
            let msg = s(&e, "message");
            let display = if msg.is_empty() || (ty == "compaction.failed" && msg.contains('\n')) {
                "Compaction failed"
            } else {
                msg
            };
            json!({"sessionUpdate": "compaction_update", "compactionId": message_id, "status": "failed", "summary": null, "error": display})
        }
    }
}

/// `ACPReplay` for one projected message.
fn replay_message(m: &Value, cwd: &str, caps: Caps) -> Vec<Value> {
    let id = s(m, "id").to_string();
    let mut out = vec![];
    match s(m, "type") {
        "user" => {
            out.push(json!({"sessionUpdate": "user_message_chunk", "messageId": id, "content": {"type": "text", "text": s(m, "text")}}));
            for f in m
                .get("files")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
            {
                let url = if f.pointer("/source/type").and_then(Value::as_str) == Some("uri") {
                    f.pointer("/source/uri")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string()
                } else {
                    format!(
                        "data:{};base64,{}",
                        s(&f, "mime"),
                        f.pointer("/source/data")
                            .and_then(Value::as_str)
                            .or_else(|| f.get("data").and_then(Value::as_str))
                            .unwrap_or("")
                    )
                };
                if let Some(chunk) =
                    file_chunk(&url, f.get("name").and_then(Value::as_str), s(&f, "mime"))
                {
                    out.push(json!({"sessionUpdate": "user_message_chunk", "messageId": id, "content": chunk}));
                }
            }
        }
        "compaction" => {
            let status = s(m, "status");
            if status != "running" {
                let st = if status == "failed" {
                    "failed"
                } else {
                    "completed"
                };
                out.push(compaction_update(
                    st,
                    &id,
                    m.get("reason").unwrap_or(&Value::Null),
                    m.get("summary").and_then(Value::as_str),
                    m.get("error"),
                    caps.compaction,
                ));
            }
        }
        "assistant" => {
            let mut reasoning = 0;
            for item in m
                .get("content")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
            {
                match s(&item, "type") {
                    "text" => out.push(json!({"sessionUpdate": "agent_message_chunk", "messageId": id, "content": {"type": "text", "text": s(&item, "text")}})),
                    "reasoning" => {
                        out.push(json!({"sessionUpdate": "agent_thought_chunk", "messageId": format!("{id}:reasoning:{reasoning}"), "content": {"type": "text", "text": s(&item, "text")}}));
                        reasoning += 1;
                    }
                    "tool" => {
                        let tid = s(&item, "id");
                        let name = s(&item, "name");
                        let state = item.get("state").cloned().unwrap_or(Value::Null);
                        let status = s(&state, "status");
                        let input = if status == "streaming" { json!({}) } else { state.get("input").cloned().unwrap_or(json!({})) };
                        let mut call = pending_tool_call(tid, name, &input, None, cwd);
                        call["sessionUpdate"] = json!("tool_call");
                        out.push(reorder_update(call));
                        let update = match status {
                            "completed" => Some(completed_update(tid, name, &input, state.get("content").unwrap_or(&json!([])), state.get("metadata"), cwd)),
                            "running" => Some(running_update(tid, name, &input, cwd)),
                            "error" => Some(error_update(tid, name, &input, state.get("content").unwrap_or(&json!([])), state.get("metadata"), state.pointer("/error/message").and_then(Value::as_str).unwrap_or(""), cwd)),
                            _ => None,
                        };
                        if let Some(mut u) = update {
                            u["sessionUpdate"] = json!("tool_call_update");
                            let u = reorder_update(u);
                            out.push(if status == "completed" { with_completed_diffs(u, name, &input, state.get("metadata"), cwd) } else { u });
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    out
}

/// `{sessionUpdate, ...rest}` key order.
fn reorder_update(v: Value) -> Value {
    let Value::Object(mut o) = v else { return v };
    let mut out = Map::new();
    if let Some(su) = o.remove("sessionUpdate") {
        out.insert("sessionUpdate".into(), su);
    }
    out.extend(o);
    Value::Object(out)
}

fn with_update(kind: &str, body: Value) -> Value {
    let mut o = Map::new();
    o.insert("sessionUpdate".into(), json!(kind));
    if let Value::Object(b) = body {
        o.extend(b);
    }
    Value::Object(o)
}

mod agent;
mod content;
mod diffs;
mod elicitation;
mod events;
mod forms;
mod goal_events;
mod mcp_state;
mod protocol;
mod tools;
mod turn;

use content::file_chunk;
use diffs::with_completed_diffs;
use events::watch_events;
use protocol::{Attached, Caps, Catalog, Conn, TurnCtl, s};
use tools::{completed_update, error_update, pending_tool_call, running_update};
use turn::TurnState;

/// Reads stdin lines on a blocking thread; an oversized message is reported as an `Err` and ends the reader.
fn spawn_stdin_reader() -> mpsc::UnboundedReceiver<Result<String, String>> {
    let (line_tx, line_rx) = mpsc::unbounded_channel::<Result<String, String>>();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut reader = std::io::BufReader::new(stdin.lock());
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if buf.len() > MAX_MESSAGE_BYTES {
                        let _ = line_tx.send(Err(format!(
                            "incoming message exceeded the {} MiB limit",
                            MAX_MESSAGE_BYTES / 1024 / 1024
                        )));
                        return;
                    }
                    let line = String::from_utf8_lossy(&buf).trim().to_string();
                    if !line.is_empty() {
                        let _ = line_tx.send(Ok(line));
                    }
                }
            }
        }
    });
    line_rx
}

/// Polls the standalone server process and describes how it exited.
async fn wait_for_server_exit(standalone: Arc<Mutex<Standalone>>) -> String {
    loop {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let status = standalone.lock().child_mut().try_wait();
        match status {
            Ok(Some(s)) => {
                #[cfg(unix)]
                {
                    use std::os::unix::process::ExitStatusExt;
                    if let Some(sig) = s.signal() {
                        return format!("signal {}", crate::service::signal_name(sig));
                    }
                }
                return format!("code {}", s.code().unwrap_or(1));
            }
            Ok(None) => {}
            Err(e) => return e.to_string(),
        }
    }
}

/// Handles stdin lines until they end (`None`) or one fails (`Some(reason)`).
async fn read_messages(
    agent: &Arc<Agent>,
    line_rx: &mut mpsc::UnboundedReceiver<Result<String, String>>,
) -> Option<String> {
    while let Some(line) = line_rx.recv().await {
        let line = match line {
            Ok(l) => l,
            Err(e) => return Some(e),
        };
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            agent.conn.send(&json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "Parse error"}}));
            continue;
        };
        handle_message(agent, msg);
    }
    None
}

/// Routes one parsed JSON-RPC message: requests run on their own task, notifications cancel turns, responses
/// complete pending outgoing requests.
fn handle_message(agent: &Arc<Agent>, msg: Value) {
    let method = msg.get("method").and_then(Value::as_str).map(String::from);
    let id = msg.get("id").cloned();
    match (method, id) {
        (Some(method), Some(id)) => {
            let agent = agent.clone();
            let params = msg.get("params").cloned().unwrap_or(json!({}));
            tokio::spawn(async move {
                let result = agent.handle(&method, params, &id).await;
                let ok = result.is_ok();
                agent.conn.respond(&id, result);
                if let Some(responded) = agent.responded.lock().remove(&id.to_string()) {
                    let _ = responded.send(true);
                }
                let after = AFTER.lock().remove(&id.to_string());
                if ok && let Some((sid, catalog)) = after {
                    agent.after_attach(&sid, &catalog);
                }
            });
        }
        (Some(method), None) => {
            let params = msg.get("params").cloned().unwrap_or(Value::Null);
            match method.as_str() {
                "session/cancel" => {
                    let a = agent.clone();
                    let sid = s(&params, "sessionId").to_string();
                    tokio::spawn(async move { a.cancel_turn(&sid, false).await });
                }
                "$/cancel_request" => {
                    let rid = params
                        .get("requestId")
                        .cloned()
                        .unwrap_or(Value::Null)
                        .to_string();
                    let sid = agent.prompt_requests.lock().get(&rid).cloned();
                    if let Some(sid) = sid {
                        let a = agent.clone();
                        tokio::spawn(async move { a.cancel_turn(&sid, false).await });
                    }
                }
                _ => {}
            }
        }
        (None, Some(id)) => {
            if let Some(n) = id.as_i64()
                && let Some(tx) = agent.conn.pending.lock().remove(&n)
            {
                let _ = tx.send(match msg.get("error") {
                    Some(e) => Err(e.clone()),
                    None => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
                });
            }
        }
        (None, None) => {}
    }
}

pub async fn run(global: &Global, input: &Input) -> anyhow::Result<i32> {
    if input.flag("login") {
        return Ok(crate::commands::auth::handle(
            crate::commands::auth::login_flow(
                global,
                None,
                None,
                vec![],
                crate::connection::Args::default(),
            )
            .await,
        ));
    }
    let (standalone, endpoint) = Standalone::start(&crate::connection::startup_dir(), Some("acp"))?;
    let standalone = Arc::new(Mutex::new(standalone));
    let conn = Arc::new(Conn {
        out: Mutex::new(std::io::stdout()),
        next_id: AtomicI64::new(0),
        pending: Mutex::new(HashMap::new()),
    });
    let agent = Arc::new(Agent {
        conn: conn.clone(),
        client: Client::new(&endpoint),
        caps: Mutex::new(Caps::default()),
        catalogs: tokio::sync::Mutex::new(HashMap::new()),
        sessions: Mutex::new(HashMap::new()),
        mcp: Mutex::new(HashMap::new()),
        turns: Mutex::new(HashMap::new()),
        prompt_requests: Mutex::new(HashMap::new()),
        unprompted: Mutex::new(HashSet::new()),
        backgrounds: Mutex::new(HashMap::new()),
        responded: Mutex::new(HashMap::new()),
    });
    tokio::spawn(watch_events(agent.clone()));

    let mut line_rx = spawn_stdin_reader();

    let exited = wait_for_server_exit(standalone.clone());
    let read = read_messages(&agent, &mut line_rx);
    let failure = tokio::select! {
        f = read => f,
        reason = exited => Some(format!("server exited unexpectedly ({reason})")),
    };
    if let Some(f) = failure {
        crate::term::write_stderr(&format!("opencode-rs acp: {f}\n"));
        std::process::exit(1);
    }
    std::process::exit(0);
}

#[cfg(test)]
mod tests;
