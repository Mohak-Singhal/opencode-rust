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
use std::io::{BufRead, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use base64::Engine;
use oc_util::Global;
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot, watch};

use oc_tools::jsdiff;
use oc_tools::patch::Hunk;

use crate::cli::parse::Input;
use crate::client::{Client, ClientError, EventStream, Req};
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
    mcp: Mutex<HashMap<String, HashMap<String, Value>>>,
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

// ---------------------------------------------------------------------------------------------
// turn engine (`acp/turn.ts`, `acp/translate.ts`)

#[derive(Clone)]
struct Child {
    id: String,
    parent: String,
    depth: i64,
    title: Option<String>,
    /// The prompt (start ID) whose turn created the child, inherited by its descendants.
    turn_id: Option<String>,
}

#[derive(Clone)]
struct Tracked {
    session: String,
    id: String,
    name: String,
    input: Value,
    metadata: Value,
}

#[derive(Clone, Default)]
struct TurnState {
    started: bool,
    tools: HashMap<String, Tracked>,
    retries: HashMap<String, Value>,
    compactions: HashMap<String, (String, Value)>,
    children: HashMap<String, Child>,
    /// Children created during the turn that have not ended yet (`openChildren`).
    open_children: HashSet<String>,
    /// Background shells that will wake their session, with the inbox ID of their notice once it is queued
    /// (`shells`, 2.3.1).
    shells: HashMap<String, Option<String>>,
    asks: HashSet<String>,
    finish: Option<String>,
    usage_turn: Option<[i64; 5]>,
    usage_last: Option<[i64; 5]>,
    step_error: Option<Value>,
    execution_error: Option<Value>,
}

enum Out {
    Update(Value),
    Child(Value),
    Permission {
        event: Value,
        tool: Option<Box<Tracked>>,
        child: Option<Box<Child>>,
    },
    Form {
        form: Value,
        child: Option<Box<Child>>,
    },
    Settled(String),
}

fn tokens(t: &Value) -> [i64; 5] {
    let n = |p: &str| t.pointer(p).and_then(Value::as_f64).unwrap_or(0.0) as i64;
    [
        n("/input"),
        n("/output"),
        n("/reasoning"),
        n("/cache/read"),
        n("/cache/write"),
    ]
}

#[derive(Clone)]
struct Ctx {
    session: String,
    cwd: String,
    /// The prompt's start ID; none for a background follower, which streams every root turn.
    start: Option<String>,
    caps: Caps,
}

/// `projectChild`: without the child capability, only children of this prompt's turn are projected as session
/// updates.
fn project_child(ctx: &Ctx, child: &Child) -> bool {
    !ctx.caps.child_updates && ctx.start.is_some() && child.turn_id == ctx.start
}

fn child_meta(c: &Child) -> Value {
    let mut m = json!({"id": c.id, "parentID": c.parent, "depth": c.depth});
    if let Some(t) = c.title.as_ref().filter(|t| !t.is_empty()) {
        m["title"] = json!(t);
    }
    json!({"opencode/child-session": m})
}

fn child_update(ctx: &Ctx, c: &Child, event: Value) -> Value {
    let mut o = Map::new();
    o.insert("rootSessionId".into(), json!(ctx.session));
    o.insert("childSessionId".into(), json!(c.id));
    o.insert("parentSessionId".into(), json!(c.parent));
    o.insert("depth".into(), json!(c.depth));
    if let Some(t) = c.title.as_ref().filter(|t| !t.is_empty()) {
        o.insert("title".into(), json!(t));
    }
    if let Value::Object(e) = event {
        o.extend(e);
    }
    Value::Object(o)
}

fn route(ctx: &Ctx, child: Option<&Child>, update: Value) -> Vec<Out> {
    let Some(c) = child else {
        return vec![Out::Update(update)];
    };
    let mut p = update.as_object().cloned().unwrap_or_default();
    let mut meta = p
        .get("_meta")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Value::Object(m) = child_meta(c) {
        meta.extend(m);
    }
    p.insert("_meta".into(), Value::Object(meta));
    let kind = p
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if kind == "tool_call" || kind == "tool_call_update" {
        if let Some(id) = p.get("toolCallId").and_then(Value::as_str) {
            let v = format!("{}:{id}", c.id);
            p.insert("toolCallId".into(), json!(v));
        }
        if let (Some(title), Some(ct)) = (
            p.get("title")
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty()),
            c.title.as_ref().filter(|t| !t.is_empty()),
        ) {
            let v = format!("{ct}: {title}");
            p.insert("title".into(), json!(v));
        }
    }
    if ctx.caps.child_updates {
        return vec![Out::Child(child_update(
            ctx,
            c,
            json!({"type": "update", "update": Value::Object(p)}),
        ))];
    }
    if project_child(ctx, c) {
        vec![Out::Update(Value::Object(p))]
    } else {
        vec![]
    }
}

fn child_status(ctx: &Ctx, c: &Child, status: &str, error: Option<&Value>) -> Vec<Out> {
    if !ctx.caps.child_updates {
        return vec![];
    }
    let mut e = json!({"type": "status", "status": status});
    if let Some(err) = error {
        e["error"] = err.clone();
    }
    vec![Out::Child(child_update(ctx, c, e))]
}

/// `parseSteering`: `{sessionId: string, prompt: unknown[]}` (Effect Schema's messages in `details`).
fn parse_steering(params: &Value) -> R<(String, Vec<Value>)> {
    let invalid = |details: &str| AcpError {
        code: -32602,
        message: "Invalid params".into(),
        data: json!({"details": details}),
    };
    let Some(o) = params.as_object() else {
        return Err(invalid("Expected object"));
    };
    let id = match o.get("sessionId") {
        None => return Err(invalid("Missing key\n  at [\"sessionId\"]")),
        Some(Value::String(id)) => id.clone(),
        Some(_) => return Err(invalid("Expected string\n  at [\"sessionId\"]")),
    };
    let prompt = match o.get("prompt") {
        None => return Err(invalid("Missing key\n  at [\"prompt\"]")),
        Some(Value::Array(p)) => p.clone(),
        Some(_) => return Err(invalid("Expected array\n  at [\"prompt\"]")),
    };
    Ok((id, prompt))
}

fn event_session(event: &Value) -> Option<String> {
    let data = event.get("data")?;
    if let Some(sid) = data.get("sessionID").and_then(Value::as_str) {
        return Some(sid.into());
    }
    if s(event, "type") == "form.created" {
        return data
            .pointer("/form/sessionID")
            .and_then(Value::as_str)
            .map(String::from);
    }
    None
}

/// `fold(state, event)` → outputs and an optional terminal.
fn fold(st: &mut TurnState, event: &Value, ctx: &Ctx) -> (Vec<Out>, Option<&'static str>) {
    let ty = s(event, "type");
    let data = event.get("data").cloned().unwrap_or(Value::Null);
    if ty == "session.created" {
        let Some(parent) = data.get("parentID").and_then(Value::as_str) else {
            return (vec![], None);
        };
        let parent_child = st.children.get(parent).cloned();
        if parent_child.is_none() && parent != ctx.session {
            return (vec![], None);
        }
        let c = Child {
            id: s(&data, "sessionID").into(),
            parent: parent.into(),
            depth: parent_child.as_ref().map(|p| p.depth + 1).unwrap_or(1),
            title: data.get("title").and_then(Value::as_str).map(String::from),
            turn_id: match &parent_child {
                Some(p) => p.turn_id.clone(),
                None => ctx.start.clone(),
            },
        };
        st.children.insert(c.id.clone(), c.clone());
        st.open_children.insert(c.id.clone());
        return (child_status(ctx, &c, "created", None), None);
    }
    let sid = event_session(event);
    let child = sid.as_ref().and_then(|s| st.children.get(s)).cloned();
    // Only a child that has not ended routes its asks.
    let open_child = child.clone().filter(|c| st.open_children.contains(&c.id));
    if ty == "permission.asked"
        && (sid.as_deref() == Some(ctx.session.as_str()) || open_child.is_some())
    {
        st.asks.insert(s(&data, "id").into());
        let tool = data
            .pointer("/source/id")
            .and_then(Value::as_str)
            .and_then(|t| st.tools.get(&format!("{}:{t}", s(&data, "sessionID"))))
            .cloned();
        return (
            vec![Out::Permission {
                event: event.clone(),
                tool: tool.map(Box::new),
                child: open_child.map(Box::new),
            }],
            None,
        );
    }
    if ty == "form.created"
        && (sid.as_deref() == Some(ctx.session.as_str()) || open_child.is_some())
    {
        let form = data.get("form").cloned().unwrap_or(Value::Null);
        st.asks.insert(s(&form, "id").into());
        return (
            vec![Out::Form {
                form,
                child: open_child.map(Box::new),
            }],
            None,
        );
    }
    let settled = match ty {
        "permission.replied" => data.get("requestID").and_then(Value::as_str),
        "form.replied" | "form.cancelled" => data.get("id").and_then(Value::as_str),
        _ => None,
    };
    if let Some(id) = settled
        && st.asks.remove(id)
    {
        return (vec![Out::Settled(id.into())], None);
    }
    let Some(sid) = sid else {
        return (vec![], None);
    };
    if sid != ctx.session && child.is_none() {
        return (vec![], None);
    }
    if ty == "session.inbox.enqueued" {
        shell_noticed(st, &data);
        return (vec![], None);
    }
    if ty == "session.inbox.delivered" || ty == "session.inbox.cancelled" {
        let inbox = s(&data, "inboxID");
        st.shells
            .retain(|_, notice| notice.as_deref() != Some(inbox));
        // A follower (no start ID) starts streaming at any root delivery, such as a subagent report or a shell's
        // notice starting a turn.
        if sid == ctx.session
            && ty == "session.inbox.delivered"
            && ctx.start.as_deref().is_none_or(|start| inbox == start)
        {
            st.started = true;
        }
        return (vec![], None);
    }
    if child.is_none() && !st.started {
        return (vec![], None);
    }
    if let Some(c) = &child {
        return match ty {
            "session.execution.started" => {
                st.open_children.insert(c.id.clone());
                (child_status(ctx, c, "running", None), None)
            }
            "session.execution.succeeded" => {
                st.open_children.remove(&c.id);
                (child_status(ctx, c, "completed", None), None)
            }
            "session.execution.interrupted" => {
                st.open_children.remove(&c.id);
                (child_status(ctx, c, "interrupted", None), None)
            }
            "session.execution.failed" => {
                st.open_children.remove(&c.id);
                (child_status(ctx, c, "failed", data.get("error")), None)
            }
            _ => (session_event(st, ty, &data, event, ctx, Some(c)), None),
        };
    }
    match ty {
        "session.step.started" => {
            st.step_error = None;
            (session_event(st, ty, &data, event, ctx, None), None)
        }
        "session.step.ended" => {
            record(st, data.get("tokens"));
            st.finish = data.get("finish").and_then(Value::as_str).map(String::from);
            (vec![], None)
        }
        "session.step.failed" => {
            if data.get("tokens").is_some_and(|t| !t.is_null()) {
                record(st, data.get("tokens"));
            }
            st.step_error = data.get("error").cloned();
            (vec![], None)
        }
        // A follower waits for the next root delivery again.
        "session.execution.succeeded" => {
            st.started = ctx.start.is_some();
            (vec![], Some("succeeded"))
        }
        "session.execution.interrupted" => {
            st.started = ctx.start.is_some();
            (vec![], Some("interrupted"))
        }
        "session.execution.failed" => {
            st.started = ctx.start.is_some();
            st.execution_error = data.get("error").cloned();
            (vec![], Some("failed"))
        }
        _ => (session_event(st, ty, &data, event, ctx, None), None),
    }
}

/// What a prompt inherits from the turn before it (`open`): its children, open children and background shells.
fn inherit(previous: &TurnState) -> TurnState {
    TurnState {
        children: previous.children.clone(),
        open_children: previous.open_children.clone(),
        shells: previous.shells.clone(),
        ..Default::default()
    }
}

/// `pending`: whether work that outlives the turn, such as a background child or shell, can still wake the session.
fn pending(st: &TurnState) -> bool {
    !st.open_children.is_empty() || !st.shells.is_empty()
}

/// `shellNoticed`: a background shell's notice wakes the session once delivered, so the shell stays pending until
/// then. Only a job's notice wakes it: a user's shell command queues one without a job ID that waits for the next
/// prompt.
fn shell_noticed(st: &mut TurnState, data: &Value) {
    if data.pointer("/item/type").and_then(Value::as_str) != Some("synthetic") {
        return;
    }
    let Some(metadata) = data.pointer("/item/payload/metadata") else {
        return;
    };
    let (Some(shell), Some(_)) = (
        metadata.get("shellID").and_then(Value::as_str),
        metadata.get("jobID").and_then(Value::as_str),
    ) else {
        return;
    };
    st.shells
        .insert(shell.into(), Some(s(data, "inboxID").into()));
}

fn record(st: &mut TurnState, t: Option<&Value>) {
    let t = tokens(t.unwrap_or(&Value::Null));
    st.usage_turn = Some(match st.usage_turn {
        Some(u) => [
            u[0] + t[0],
            u[1] + t[1],
            u[2] + t[2],
            u[3] + t[3],
            u[4] + t[4],
        ],
        None => t,
    });
    st.usage_last = Some(t);
}

fn session_event(
    st: &mut TurnState,
    ty: &str,
    data: &Value,
    event: &Value,
    ctx: &Ctx,
    child: Option<&Child>,
) -> Vec<Out> {
    let sid = child
        .map(|c| c.id.clone())
        .unwrap_or_else(|| ctx.session.clone());
    let send = |u: Value| route(ctx, child, u);
    let standard = ctx.caps.compaction && (child.is_none() || ctx.caps.child_updates);
    let tool_key = |id: &str| format!("{}:{id}", s(data, "sessionID"));
    match ty {
        "session.step.started" => {
            if st.retries.remove(&sid).is_none() {
                return vec![];
            }
            send(json!({"sessionUpdate": "session_info_update", "_meta": {"opencode/retry": null}}))
        }
        "session.retry.scheduled" => {
            let at = data.get("at").and_then(Value::as_i64).unwrap_or(0);
            let retry = json!({
                "attempt": data.get("attempt"),
                "nextRetryAt": chrono::DateTime::from_timestamp_millis(at).map(|d| d.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()).unwrap_or_default(),
                "error": data.get("error"),
            });
            st.retries.insert(sid, retry.clone());
            send(
                json!({"sessionUpdate": "session_info_update", "_meta": {"opencode/retry": retry}}),
            )
        }
        "session.compaction.started" | "session.compaction.ended" | "session.compaction.failed" => {
            let reason = data.get("reason").cloned().unwrap_or(Value::Null);
            let open_id = || {
                data.get("inputID")
                    .and_then(Value::as_str)
                    .map(String::from)
                    .unwrap_or_else(|| oc_schema::id::message_from_event(s(event, "id")))
            };
            match ty {
                "session.compaction.started" => {
                    let id = open_id();
                    st.compactions.insert(sid, (id.clone(), reason.clone()));
                    send(compaction_update(
                        "started", &id, &reason, None, None, standard,
                    ))
                }
                "session.compaction.ended" => match st.compactions.remove(&sid) {
                    None => vec![],
                    Some((id, _)) => send(compaction_update(
                        "completed",
                        &id,
                        &reason,
                        data.get("text").and_then(Value::as_str),
                        None,
                        standard,
                    )),
                },
                _ => {
                    let current = st.compactions.remove(&sid);
                    let (id, opened) = match current {
                        Some((id, _)) => (id, true),
                        None => (open_id(), false),
                    };
                    let mut out = vec![];
                    if !opened && standard {
                        out.extend(send(compaction_update(
                            "started", &id, &reason, None, None, standard,
                        )));
                    }
                    out.extend(send(compaction_update(
                        "failed",
                        &id,
                        &reason,
                        None,
                        data.get("error"),
                        standard,
                    )));
                    out
                }
            }
        }
        "session.compaction.delta" => match st.compactions.get(&sid) {
            Some((id, _)) if standard => send(
                json!({"sessionUpdate": "compaction_summary_chunk", "compactionId": id, "content": {"type": "text", "text": s(data, "text")}}),
            ),
            _ => vec![],
        },
        "session.text.delta" => send(
            json!({"sessionUpdate": "agent_message_chunk", "messageId": s(data, "assistantMessageID"), "content": {"type": "text", "text": s(data, "delta")}}),
        ),
        "session.reasoning.delta" => send(json!({
            "sessionUpdate": "agent_thought_chunk",
            "messageId": format!("{}:reasoning:{}", s(data, "assistantMessageID"), data.get("ordinal").cloned().unwrap_or(Value::Null)),
            "content": {"type": "text", "text": s(data, "delta")},
        })),
        "session.tool.input.started" => {
            let id = s(data, "id");
            st.tools.insert(
                tool_key(id),
                Tracked {
                    session: s(data, "sessionID").into(),
                    id: id.into(),
                    name: s(data, "name").into(),
                    input: json!({}),
                    metadata: json!({}),
                },
            );
            send(with_update(
                "tool_call",
                pending_tool_call(id, s(data, "name"), &json!({}), None, &ctx.cwd),
            ))
        }
        "session.tool.called" => {
            let id = s(data, "id");
            let k = tool_key(id);
            let mut t = st.tools.get(&k).cloned().unwrap_or(Tracked {
                session: s(data, "sessionID").into(),
                id: id.into(),
                name: "tool".into(),
                input: json!({}),
                metadata: json!({}),
            });
            t.input = data.get("input").cloned().unwrap_or(json!({}));
            st.tools.insert(k, t.clone());
            send(with_update(
                "tool_call_update",
                running_update(id, &t.name, &t.input, &ctx.cwd),
            ))
        }
        "session.tool.progress" => {
            let id = s(data, "id");
            let k = tool_key(id);
            let Some(t) = st.tools.get_mut(&k) else {
                return vec![];
            };
            t.metadata = data.get("metadata").cloned().unwrap_or(json!({}));
            let t = t.clone();
            send(with_update(
                "tool_call_update",
                running_update(id, &t.name, &t.input, &ctx.cwd),
            ))
        }
        "session.tool.success" => {
            let id = s(data, "id");
            let t = st.tools.remove(&tool_key(id)).unwrap_or(Tracked {
                session: sid.clone(),
                id: id.into(),
                name: "tool".into(),
                input: json!({}),
                metadata: json!({}),
            });
            // A shell moved to the background reports its end through a notice that wakes the session. A command
            // that exits at once can queue its notice first; keep the notice it already has.
            if data.pointer("/metadata/status").and_then(Value::as_str) == Some("running")
                && let Some(shell) = data.pointer("/metadata/shellID").and_then(Value::as_str)
            {
                st.shells.entry(shell.into()).or_insert(None);
            }
            let update = with_update(
                "tool_call_update",
                completed_update(
                    id,
                    &t.name,
                    &t.input,
                    data.get("content").unwrap_or(&json!([])),
                    data.get("metadata"),
                    &ctx.cwd,
                ),
            );
            send(with_completed_diffs(
                update,
                &t.name,
                &t.input,
                data.get("metadata"),
                &ctx.cwd,
            ))
        }
        "session.tool.failed" => {
            let id = s(data, "id");
            let t = st.tools.remove(&tool_key(id)).unwrap_or(Tracked {
                session: sid.clone(),
                id: id.into(),
                name: "tool".into(),
                input: json!({}),
                metadata: json!({}),
            });
            let metadata = data
                .get("metadata")
                .filter(|m| !m.is_null())
                .cloned()
                .unwrap_or(t.metadata.clone());
            let content = data
                .get("content")
                .filter(|c| !c.is_null())
                .cloned()
                .unwrap_or(json!([]));
            send(with_update(
                "tool_call_update",
                error_update(
                    id,
                    &t.name,
                    &t.input,
                    &content,
                    Some(&metadata),
                    data.pointer("/error/message")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                    &ctx.cwd,
                ),
            ))
        }
        _ => vec![],
    }
}

fn abandon(st: &mut TurnState, ctx: &Ctx) -> Vec<Out> {
    let mut out = vec![];
    for t in std::mem::take(&mut st.tools).into_values() {
        let child = st.children.get(&t.session).cloned();
        out.extend(route(
            ctx,
            child.as_ref(),
            with_update(
                "tool_call_update",
                error_update(
                    &t.id,
                    &t.name,
                    &t.input,
                    &json!([]),
                    Some(&t.metadata),
                    "Cancelled",
                    &ctx.cwd,
                ),
            ),
        ));
    }
    if let Some((id, reason)) = st.compactions.remove(&ctx.session) {
        out.extend(route(
            ctx,
            None,
            compaction_update(
                "failed",
                &id,
                &reason,
                None,
                Some(&json!({"type": "aborted", "message": "Compaction cancelled"})),
                ctx.caps.compaction,
            ),
        ));
    }
    out
}

/// One queued ask (permission or form) with its fallback.
mod agent;
mod forms;
mod protocol;

use forms::*;
use protocol::*;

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

    // stdin reader (blocking thread)
    let (line_tx, mut line_rx) = mpsc::unbounded_channel::<Result<String, String>>();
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

    let exited = {
        let standalone = standalone.clone();
        async move {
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
    };
    let read = async {
        while let Some(line) = line_rx.recv().await {
            let line = match line {
                Ok(l) => l,
                Err(e) => return Some(e),
            };
            let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                conn.send(&json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "Parse error"}}));
                continue;
            };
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
                        && let Some(tx) = conn.pending.lock().remove(&n)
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
        None
    };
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
mod tests {
    use super::*;

    fn catalog() -> Catalog {
        Catalog {
            models: vec![
                json!({"providerID": "b", "id": "m2", "name": "Two", "variants": [{"id": "high"}, {"id": "x-high"}]}),
                json!({"providerID": "a", "id": "m1", "name": "One"}),
            ],
            default_model: json!({"providerID": "a", "id": "m1"}),
            modes: vec![
                json!({"id": "build", "name": "Build", "description": ""}),
                json!({"id": "plan", "name": "Plan", "description": "Plans"}),
            ],
            default_mode: "build".into(),
            commands: vec![json!({"name": "review"})],
        }
    }

    #[test]
    fn config_options_shape() {
        let c = catalog();
        let opts = config_options(
            &c,
            &Selection {
                model: Some(json!({"providerID": "b", "id": "m2", "variant": "x-high"})),
                mode: None,
            },
        );
        assert_eq!(opts[0]["currentValue"], "b/m2");
        assert_eq!(opts[0]["options"][0]["value"], "a/m1");
        assert_eq!(opts[1]["id"], "effort");
        assert_eq!(opts[1]["currentValue"], "x-high");
        assert_eq!(
            opts[1]["options"][1],
            json!({"value": "x-high", "name": "X High"})
        );
        assert_eq!(opts[1]["options"][2]["value"], "default");
        assert_eq!(
            opts[2]["options"][0],
            json!({"value": "build", "name": "Build"})
        );
        assert_eq!(opts[2]["options"][1]["description"], "Plans");
        assert_eq!(
            available_commands(&c)[1],
            json!({"name": "compact", "description": "Compact the session"})
        );
    }

    #[test]
    fn changes() {
        let c = catalog();
        let sel = Selection::default();
        let Change::Model(m) = resolve_change(&c, &sel, "model", "b/m2/high").ok().unwrap() else {
            panic!()
        };
        assert_eq!(m, json!({"providerID": "b", "id": "m2", "variant": "high"}));
        assert_eq!(
            resolve_change(&c, &sel, "model", "z/q")
                .err()
                .unwrap()
                .message,
            "Invalid params: model not found: z/q"
        );
        assert_eq!(
            resolve_change(&c, &sel, "mode", "nope").err().unwrap().data,
            json!({"mode": "nope"})
        );
        assert_eq!(
            resolve_change(&c, &sel, "other", "x")
                .err()
                .unwrap()
                .message,
            "Invalid params: unknown config option: other"
        );
    }

    #[test]
    fn prompt_conversion() {
        let c = catalog();
        let blocks = vec![
            json!({"type": "text", "text": "hi"}),
            json!({"type": "text", "text": "ctx", "annotations": {"audience": ["assistant"]}}),
            json!({"type": "resource_link", "uri": "https://x/remote.png", "name": "remote.png"}),
            json!({"type": "resource", "resource": {"uri": "file:///tmp/a.rs#L3", "text": "code"}}),
        ];
        let p = prepare(&c, &blocks).ok().unwrap();
        assert_eq!(
            p.text,
            "hi\n[remote.png](https://x/remote.png)\n[/tmp/a.rs:3]\ncode"
        );
        assert_eq!(p.synthetic, vec!["ctx"]);
        let p = prepare(&c, &[json!({"type": "text", "text": "/review  a b "})])
            .ok()
            .unwrap();
        assert_eq!(p.slash, Some(("review".into(), "a b".into())));
        assert!(p.command.is_some());
        assert!(
            prepare(&c, &[json!({"type": "image"})])
                .err()
                .unwrap()
                .message
                .contains("image content has no data or uri")
        );
    }

    #[test]
    fn tool_shapes() {
        let call = pending_tool_call(
            "t1",
            "bash",
            &json!({"command": "printf hello"}),
            None,
            "/workspace",
        );
        assert_eq!(call["title"], "printf hello");
        assert_eq!(call["kind"], "execute");
        assert_eq!(call["locations"], json!([{"path": "/workspace"}]));
        assert_eq!(
            call["rawInput"],
            json!({"command": "printf hello", "cwd": "/workspace"})
        );
        let w = if cfg!(windows) { r"C:\w" } else { "/w" };
        let err = error_update(
            "t",
            "read",
            &json!({"path": "a.txt"}),
            &json!([]),
            None,
            "boom",
            w,
        );
        assert_eq!(
            err["content"],
            json!([{"type": "content", "content": {"type": "text", "text": "boom"}}])
        );
        assert_eq!(
            err["locations"],
            json!([{"path": std::path::Path::new(w).join("a.txt")}])
        );
    }

    const PATCH: &str = "*** Begin Patch\n*** Update File: b.py\n@@\n def f():\n-    x = 1\n+    x = 2\n     return x\n*** Update File: e.py\n@@\n     a = 1\n-    b = 2\n+    b = 3\n     c = 3\n*** Add File: c.txt\n+hello\n*** Delete File: gone.txt\n*** End Patch";

    fn file(file: &str, patch: &str, status: &str) -> Value {
        json!({"file": file, "patch": patch, "status": status, "additions": 1, "deletions": 1})
    }

    /// Recorded from upstream 2.1.4 `opencode acp` completing a patch call (e.py's patch is trimmed by core, so
    /// its old text is rebuilt from the patch hunks).
    #[test]
    fn completed_patch_diffs_match_upstream() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().display().to_string();
        std::fs::write(
            dir.path().join("b.py"),
            "def f():\n    x = 2\n    return x\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("e.py"), "    a = 1\n    b = 3\n    c = 3\n").unwrap();
        std::fs::write(dir.path().join("c.txt"), "hello\n").unwrap();
        let metadata = json!({"files": [
            file("b.py", "Index: b.py\n===================================================================\n--- b.py\n+++ b.py\n@@ -1,3 +1,3 @@\n def f():\n-    x = 1\n+    x = 2\n     return x\n", "modified"),
            file("e.py", "Index: e.py\n===================================================================\n--- e.py\n+++ e.py\n@@ -1,3 +1,3 @@\n a = 1\n-b = 2\n+b = 3\n c = 3\n", "modified"),
            file("c.txt", "Index: c.txt\n===================================================================\n--- c.txt\n+++ c.txt\n@@ -0,0 +1,1 @@\n+hello\n", "added"),
            file("gone.txt", "Index: gone.txt\n===================================================================\n--- gone.txt\n+++ gone.txt\n@@ -1,1 +0,0 @@\n-bye\n", "deleted"),
        ], "truncated": false});
        let input = json!({"patchText": PATCH});
        let update = with_update(
            "tool_call_update",
            completed_update(
                "call_patch",
                "patch",
                &input,
                &json!([{"type": "text", "text": "Success."}]),
                Some(&metadata),
                &cwd,
            ),
        );
        let update = with_completed_diffs(update, "patch", &input, Some(&metadata), &cwd);
        let p = |f: &str| dir.path().join(f).display().to_string();
        assert_eq!(
            update["content"],
            json!([
                {"type": "content", "content": {"type": "text", "text": "Success."}},
                {"type": "diff", "path": p("b.py"), "oldText": "def f():\n    x = 1\n    return x\n", "newText": "def f():\n    x = 2\n    return x\n"},
                {"type": "diff", "path": p("e.py"), "oldText": "    a = 1\n    b = 2\n    c = 3\n", "newText": "    a = 1\n    b = 3\n    c = 3\n"},
                {"type": "diff", "path": p("c.txt"), "oldText": null, "newText": "hello\n"},
                {"type": "diff", "path": p("gone.txt"), "oldText": "bye\n", "newText": ""},
            ])
        );
        let keys: Vec<&String> = update.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            [
                "sessionUpdate",
                "toolCallId",
                "status",
                "locations",
                "content",
                "rawOutput"
            ]
        );
        // The same trimmed patch on an edit call has no hunks to rebuild from, so that file gets no diff.
        let edit = with_completed_diffs(
            with_update("tool_call_update", json!({"content": []})),
            "edit",
            &json!({}),
            Some(&metadata),
            &cwd,
        );
        assert_eq!(edit["content"].as_array().unwrap().len(), 3);
        // One file that doesn't decode drops them all; other updates pass through.
        let bad = json!({"files": [metadata["files"][0].clone(), {"file": "x", "patch": "", "status": "renamed", "additions": 0, "deletions": 0}]});
        assert_eq!(
            with_completed_diffs(
                with_update("tool_call_update", json!({"content": []})),
                "edit",
                &json!({}),
                Some(&bad),
                &cwd
            )["content"],
            json!([])
        );
        assert_eq!(
            with_completed_diffs(
                json!({"sessionUpdate": "tool_call"}),
                "edit",
                &json!({}),
                Some(&metadata),
                &cwd
            ),
            json!({"sessionUpdate": "tool_call"})
        );
    }

    // `completed-diffs.test.ts`
    #[test]
    fn leaves_a_scripts_changes_alone() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().display().to_string();
        std::fs::write(dir.path().join("a.txt"), "a\nb\nc\n").unwrap();
        let update = json!({"sessionUpdate": "tool_call_update", "toolCallId": "call_1", "status": "completed"});
        let metadata = json!({"files": [
            {"file": "a.txt", "status": "modified", "additions": 1, "deletions": 0, "patch": "@@ -1 +1,2 @@\n a\n+b\n"},
            {"file": "a.txt", "status": "modified", "additions": 1, "deletions": 0, "patch": "@@ -1,2 +1,3 @@\n a\n b\n+c\n"},
        ]});
        assert_eq!(
            with_completed_diffs(
                update.clone(),
                "execute",
                &json!({"code": "1"}),
                Some(&metadata),
                &cwd
            ),
            update
        );
    }

    /// Recorded from upstream 2.1.4's permission requests for the same patch and for an edit.
    #[test]
    fn permission_previews_match_upstream() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().display().to_string();
        std::fs::write(
            dir.path().join("b.py"),
            "def f():\n    x = 1\n    return x\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("e.py"), "    a = 1\n    b = 2\n    c = 3\n").unwrap();
        std::fs::write(dir.path().join("gone.txt"), "bye\n").unwrap();
        std::fs::write(dir.path().join("a.txt"), "one\ntwo\nthree\n").unwrap();
        let p = |f: &str| dir.path().join(f).display().to_string();
        let tool = Tracked {
            session: "s".into(),
            id: "call_patch".into(),
            name: "patch".into(),
            input: json!({"patchText": PATCH}),
            metadata: json!({}),
        };
        let params = permission_params(
            "root",
            &cwd,
            &json!({"id": "per", "action": "edit", "resources": []}),
            Some(&tool),
            None,
        );
        let call = &params["toolCall"];
        assert_eq!(call["title"], "4 files");
        assert_eq!(
            call["content"],
            json!([
                {"type": "diff", "path": p("b.py"), "oldText": "def f():\n    x = 1\n    return x\n", "newText": "def f():\n    x = 2\n    return x\n"},
                {"type": "diff", "path": p("e.py"), "oldText": "    a = 1\n    b = 2\n    c = 3\n", "newText": "    a = 1\n    b = 3\n    c = 3\n"},
                {"type": "diff", "path": p("c.txt"), "oldText": null, "newText": "hello\n"},
                {"type": "diff", "path": p("gone.txt"), "oldText": "bye\n", "newText": ""},
            ])
        );
        let keys: Vec<&String> = call.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            [
                "toolCallId",
                "name",
                "title",
                "kind",
                "status",
                "locations",
                "rawInput",
                "content"
            ]
        );

        let edit = Tracked {
            session: "s".into(),
            id: "call_edit".into(),
            name: "edit".into(),
            input: json!({"path": "a.txt", "oldString": "two", "newString": "TWO"}),
            metadata: json!({}),
        };
        let data = json!({"id": "per", "action": "edit", "resources": [], "metadata": {"files": [file("a.txt", "Index: a.txt\n===================================================================\n--- a.txt\n+++ a.txt\n@@ -1,3 +1,3 @@\n one\n-two\n+TWO\n three\n", "modified")]}});
        let call = permission_params("root", &cwd, &data, Some(&edit), None)["toolCall"].clone();
        assert_eq!(call["title"], "a.txt");
        assert_eq!(
            call["content"],
            json!([{"type": "diff", "path": p("a.txt"), "oldText": "one\ntwo\nthree\n", "newText": "one\nTWO\nthree\n"}])
        );
        // A file that no longer matches its patch is left out; a missing file drops every preview.
        std::fs::write(dir.path().join("a.txt"), "changed\n").unwrap();
        assert!(
            permission_params("root", &cwd, &data, Some(&edit), None)["toolCall"]
                .get("content")
                .is_none()
        );
        std::fs::remove_file(dir.path().join("a.txt")).unwrap();
        assert!(
            permission_params("root", &cwd, &data, Some(&edit), None)["toolCall"]
                .get("content")
                .is_none()
        );
    }

    #[test]
    fn fold_text_and_terminal() {
        let ctx = Ctx {
            session: "ses_1".into(),
            cwd: "/w".into(),
            start: Some("msg_1".into()),
            caps: Caps::default(),
        };
        let mut st = TurnState::default();
        let ev = |ty: &str, data: Value| json!({"id": "evt_1", "type": ty, "data": data});
        assert!(
            fold(
                &mut st,
                &ev(
                    "session.text.delta",
                    json!({"sessionID": "ses_1", "assistantMessageID": "msg_2", "delta": "x"})
                ),
                &ctx
            )
            .0
            .is_empty()
        );
        fold(
            &mut st,
            &ev(
                "session.inbox.delivered",
                json!({"sessionID": "ses_1", "inboxID": "msg_1"}),
            ),
            &ctx,
        );
        let (out, _) = fold(
            &mut st,
            &ev(
                "session.text.delta",
                json!({"sessionID": "ses_1", "assistantMessageID": "msg_2", "delta": "x"}),
            ),
            &ctx,
        );
        assert!(matches!(&out[0], Out::Update(u) if u["sessionUpdate"] == "agent_message_chunk"));
        fold(
            &mut st,
            &ev(
                "session.step.ended",
                json!({"sessionID": "ses_1", "finish": "stop", "tokens": {"input": 100, "output": 40, "reasoning": 7, "cache": {"read": 11, "write": 13}}}),
            ),
            &ctx,
        );
        assert_eq!(st.usage_turn.unwrap().iter().sum::<i64>(), 171);
        let (_, t) = fold(
            &mut st,
            &ev("session.execution.succeeded", json!({"sessionID": "ses_1"})),
            &ctx,
        );
        assert_eq!(t, Some("succeeded"));
    }

    /// turn.test.ts "shows nested and background child work and routes its permissions" (2.3.0): the turn folds the
    /// nested child's work; once it ends with `ses_background` still open, the follower takes over the same feed after
    /// the response. It sends that child's updates (none without the child capability) and asks; an ask after the
    /// child ended is not routed. The root's own turn, started by the child's report, is streamed, and its end with no
    /// child open stops the follower.
    #[test]
    fn background_follower_after_turn() {
        let ev = |ty: &str, data: Value| json!({"id": "", "type": ty, "data": data});
        let created = |id: &str, parent: &str, title: &str| {
            ev(
                "session.created",
                json!({"sessionID": id, "parentID": parent, "title": title, "location": {"directory": "/workspace"}}),
            )
        };
        let started = |id: &str| ev("session.execution.started", json!({"sessionID": id}));
        let succeeded = |id: &str| ev("session.execution.succeeded", json!({"sessionID": id}));
        let asked = |sid: &str, id: &str, extra: Value| {
            let mut data = json!({"id": id, "sessionID": sid, "action": "read", "resources": ["*"], "metadata": {"command": "printf hello"}});
            data.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            ev("permission.asked", data)
        };
        let describe = |outs: Vec<Out>| -> Vec<String> {
            outs.into_iter()
                .map(|o| match o {
                    Out::Update(u) => {
                        format!("update {} {}", s(&u, "sessionUpdate"), s(&u, "toolCallId"))
                    }
                    Out::Child(c) => match s(&c, "type") {
                        "status" => {
                            format!("child {} {}", s(&c, "childSessionId"), s(&c, "status"))
                        }
                        _ => format!(
                            "child {} {}",
                            s(&c, "childSessionId"),
                            c.pointer("/update/sessionUpdate")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                        ),
                    },
                    Out::Permission { event, child, .. } => format!(
                        "ask {} {}",
                        event
                            .pointer("/data/id")
                            .and_then(Value::as_str)
                            .unwrap_or(""),
                        child.map(|c| c.id).unwrap_or_default()
                    ),
                    Out::Form { .. } => "form".into(),
                    Out::Settled(id) => format!("settled {id}"),
                })
                .collect()
        };
        for child_updates in [false, true] {
            let ctx = Ctx {
                session: "ses_root".into(),
                cwd: "/workspace".into(),
                start: Some("msg_in".into()),
                caps: Caps {
                    child_updates,
                    ..Default::default()
                },
            };
            let mut st = TurnState::default();
            let turn = [
                ev(
                    "session.inbox.delivered",
                    json!({"sessionID": "ses_root", "inboxID": "msg_in"}),
                ),
                created("ses_child", "ses_root", "Explore code"),
                started("ses_child"),
                created("ses_grandchild", "ses_child", "Deeper"),
                ev(
                    "session.tool.input.started",
                    json!({"sessionID": "ses_grandchild", "assistantMessageID": "msg_tools", "id": "call_read", "name": "read"}),
                ),
                ev(
                    "session.tool.called",
                    json!({"sessionID": "ses_grandchild", "assistantMessageID": "msg_tools", "id": "call_read", "input": {"path": "/workspace/src/index.ts"}}),
                ),
                asked(
                    "ses_grandchild",
                    "perm_child",
                    json!({"source": {"type": "tool", "messageID": "msg_child", "id": "call_read"}}),
                ),
                ev(
                    "session.tool.success",
                    json!({"sessionID": "ses_grandchild", "assistantMessageID": "msg_tools", "id": "call_read", "metadata": {}, "content": [{"type": "text", "text": "source"}]}),
                ),
                succeeded("ses_grandchild"),
                created("ses_background", "ses_root", "Research"),
                succeeded("ses_child"),
                succeeded("ses_root"),
            ];
            let mut during = vec![];
            let mut terminal = None;
            for e in &turn {
                let (outs, t) = fold(&mut st, e, &ctx);
                during.extend(describe(outs));
                terminal = terminal.or(t);
            }
            assert_eq!(terminal, Some("succeeded"));
            assert_eq!(
                st.open_children,
                HashSet::from(["ses_background".to_string()])
            );
            let expected: Vec<&str> = if child_updates {
                vec![
                    "child ses_child created",
                    "child ses_child running",
                    "child ses_grandchild created",
                    "child ses_grandchild tool_call",
                    "child ses_grandchild tool_call_update",
                    "ask perm_child ses_grandchild",
                    "child ses_grandchild tool_call_update",
                    "child ses_grandchild completed",
                    "child ses_background created",
                    "child ses_child completed",
                ]
            } else {
                vec![
                    "update tool_call ses_grandchild:call_read",
                    "update tool_call_update ses_grandchild:call_read",
                    "ask perm_child ses_grandchild",
                    "update tool_call_update ses_grandchild:call_read",
                ]
            };
            assert_eq!(during, expected, "child capability: {child_updates}");

            // The handoff: the follower works on a copy of the state, without a start ID, on the events after the
            // terminal.
            let mut st = TurnState {
                started: false,
                ..st.clone()
            };
            let follower = Ctx {
                start: None,
                ..ctx.clone()
            };
            let mut after = vec![];
            let mut stopped = false;
            let later = [
                started("ses_background"),
                ev(
                    "session.text.delta",
                    json!({"sessionID": "ses_root", "assistantMessageID": "msg_root", "ordinal": 0, "delta": "root"}),
                ),
                asked(
                    "ses_background",
                    "perm_background",
                    json!({"metadata": {"path": "/workspace/notes.md"}}),
                ),
                ev(
                    "permission.replied",
                    json!({"sessionID": "ses_background", "requestID": "perm_background", "reply": "once"}),
                ),
                ev(
                    "session.text.delta",
                    json!({"sessionID": "ses_background", "assistantMessageID": "msg_background", "ordinal": 0, "delta": "late"}),
                ),
                succeeded("ses_background"),
                asked("ses_background", "perm_after_end", json!({})),
                ev(
                    "session.inbox.delivered",
                    json!({"sessionID": "ses_root", "inboxID": "msg_report"}),
                ),
                ev(
                    "session.text.delta",
                    json!({"sessionID": "ses_root", "assistantMessageID": "msg_reaction", "ordinal": 0, "delta": "reaction"}),
                ),
                succeeded("ses_root"),
            ];
            for e in &later {
                assert!(!stopped, "the follower stops at the root's terminal");
                let (outs, terminal) = fold(&mut st, e, &follower);
                after.extend(describe(outs));
                stopped = terminal.is_some() && st.open_children.is_empty();
            }
            assert!(stopped);
            let expected: Vec<&str> = if child_updates {
                vec![
                    "child ses_background running",
                    "ask perm_background ses_background",
                    "settled perm_background",
                    "child ses_background agent_message_chunk",
                    "child ses_background completed",
                    "update agent_message_chunk ",
                ]
            } else {
                vec![
                    "ask perm_background ses_background",
                    "settled perm_background",
                    "update agent_message_chunk ",
                ]
            };
            assert_eq!(after, expected, "child capability: {child_updates}");
            assert!(!st.started);
            // A child of a followed child is followed too, but its updates are not projected for the follower.
            let child = |id: &str, turn: Option<&str>| Child {
                id: id.into(),
                parent: "ses_root".into(),
                depth: 1,
                title: None,
                turn_id: turn.map(String::from),
            };
            let mut st = TurnState {
                children: HashMap::from([("ses_a".into(), child("ses_a", Some("msg_in")))]),
                ..Default::default()
            };
            fold(&mut st, &created("ses_b", "ses_a", "Nested"), &follower);
            assert!(st.open_children.contains("ses_b"));
            assert_eq!(st.children["ses_b"].turn_id.as_deref(), Some("msg_in"));
            assert!(!project_child(&follower, &st.children["ses_b"]));
            assert_eq!(project_child(&ctx, &st.children["ses_b"]), !child_updates);
            assert!(!project_child(&ctx, &child("ses_old", Some("msg_older"))));
        }
    }

    fn ev(ty: &str, data: Value) -> Value {
        json!({"id": "", "type": ty, "data": data})
    }

    /// wire-fixture.ts `backgroundShell` (2.3.1): the calls of a shell the model ran in the background.
    fn background_shell(sid: &str, shell: &str) -> Vec<Value> {
        let call = format!("call_{shell}");
        vec![
            ev(
                "session.tool.input.started",
                json!({"sessionID": sid, "assistantMessageID": "msg_tools", "id": call, "name": "shell"}),
            ),
            ev(
                "session.tool.called",
                json!({"sessionID": sid, "assistantMessageID": "msg_tools", "id": call, "input": {"command": "build", "background": true}, "executed": false}),
            ),
            ev(
                "session.tool.success",
                json!({"sessionID": sid, "assistantMessageID": "msg_tools", "id": call, "metadata": {"shellID": shell, "status": "running"}, "content": [{"type": "text", "text": "backgrounded"}], "executed": true}),
            ),
        ]
    }

    /// wire-fixture.ts `shellNotice` (2.3.1): a finished shell's notice. A background job's carries its job ID; a
    /// user's shell command's has none.
    fn shell_notice(sid: &str, inbox: &str, shell: &str, job: bool) -> Value {
        let mut metadata = json!({"source": "shell", "shellID": shell});
        if job {
            metadata["jobID"] = json!(shell);
        }
        ev(
            "session.inbox.enqueued",
            json!({"sessionID": sid, "inboxID": inbox, "item": {"type": "synthetic", "payload": {"text": format!("<background-result kind=\"shell\" id=\"{shell}\" state=\"completed\">"), "metadata": metadata}, "delivery": "steer"}}),
        )
    }

    fn delivered(sid: &str, inbox: &str) -> Value {
        ev(
            "session.inbox.delivered",
            json!({"sessionID": sid, "inboxID": inbox}),
        )
    }

    fn succeeded(sid: &str) -> Value {
        ev("session.execution.succeeded", json!({"sessionID": sid}))
    }

    fn text_delta(sid: &str, message: &str, delta: &str) -> Value {
        ev(
            "session.text.delta",
            json!({"sessionID": sid, "assistantMessageID": message, "ordinal": 0, "delta": delta}),
        )
    }

    /// Folds `events` from a fresh state; returns the state, the updates and the first terminal.
    fn fold_all(
        st: &mut TurnState,
        ctx: &Ctx,
        events: &[Value],
    ) -> (Vec<Value>, Option<&'static str>) {
        let mut updates = vec![];
        let mut terminal = None;
        for e in events {
            let (outs, t) = fold(st, e, ctx);
            terminal = terminal.or(t);
            updates.extend(outs.into_iter().filter_map(|o| match o {
                Out::Update(u) => Some(u),
                _ => None,
            }));
        }
        (updates, terminal)
    }

    /// translate.test.ts (2.3.1, #64262): background shells keep the turn's work pending until their notice is
    /// delivered or cancelled; a user's shell command (no job ID) is never pending.
    #[test]
    fn background_shells_stay_pending_until_their_notice_settles() {
        let root = "ses_root";
        let ctx = Ctx {
            session: root.into(),
            cwd: "/workspace".into(),
            start: Some("msg_input".into()),
            caps: Caps::default(),
        };
        let live = |events: Vec<Value>| [vec![delivered(root, "msg_input")], events].concat();
        let shell = || background_shell(root, "sh_bg");
        let rows: Vec<(&str, Vec<Value>, Option<&str>, bool)> = vec![
            ("keeps a background shell pending after its turn ends", live([shell(), vec![succeeded(root)]].concat()), Some("succeeded"), true),
            (
                "keeps a background shell pending until its queued notice is delivered",
                live([shell(), vec![shell_notice(root, "msg_notice", "sh_bg", true), succeeded(root)]].concat()),
                Some("succeeded"),
                true,
            ),
            (
                "settles a background shell once its notice is delivered",
                live([shell(), vec![shell_notice(root, "msg_notice", "sh_bg", true), delivered(root, "msg_notice")]].concat()),
                None,
                false,
            ),
            (
                "settles a background shell whose notice is cancelled",
                live([shell(), vec![shell_notice(root, "msg_notice", "sh_bg", true), ev("session.inbox.cancelled", json!({"sessionID": root, "inboxID": "msg_notice"}))]].concat()),
                None,
                false,
            ),
            (
                "settles a shell that exits before its call's result arrives",
                live([vec![shell_notice(root, "msg_notice", "sh_fast", true)], background_shell(root, "sh_fast"), vec![delivered(root, "msg_notice")]].concat()),
                None,
                false,
            ),
            (
                "leaves a user's shell command, whose notice waits for the next prompt, out of pending work",
                live(vec![shell_notice(root, "msg_user_shell", "sh_user", false), succeeded(root)]),
                Some("succeeded"),
                false,
            ),
            (
                "keeps a finished child's background shell pending",
                live(
                    [
                        vec![
                            ev("session.created", json!({"sessionID": "ses_child", "parentID": root, "title": "Explore", "location": {"directory": "/workspace"}})),
                            ev("session.execution.started", json!({"sessionID": "ses_child"})),
                        ],
                        background_shell("ses_child", "sh_child"),
                        vec![succeeded("ses_child"), succeeded(root)],
                    ]
                    .concat(),
                ),
                Some("succeeded"),
                true,
            ),
        ];
        for (name, events, terminal, expected) in rows {
            let mut st = TurnState::default();
            let (_, t) = fold_all(&mut st, &ctx, &events);
            assert_eq!(t, terminal, "{name}");
            assert_eq!(pending(&st), expected, "{name}");
        }
        // The shell's call itself still completes for the client.
        let mut st = TurnState::default();
        let (updates, _) = fold_all(&mut st, &ctx, &live(shell()));
        assert_eq!(
            updates.last().map(|u| (
                s(u, "sessionUpdate").to_string(),
                s(u, "status").to_string()
            )),
            Some(("tool_call_update".into(), "completed".into()))
        );
        assert_eq!(st.shells, HashMap::from([("sh_bg".to_string(), None)]));
    }

    /// translate.ts `recordStep`/`response` (2.3.1): a prompt's usage sums every step of its execution. A background
    /// shell that finishes within the turn adds a step only when its notice arrives after the next step took its input
    /// (the notice then wakes one more step before the execution ends); delivered with that step's input, it adds none.
    /// Either way the shell is settled by the end of the turn.
    #[test]
    fn prompt_usage_sums_the_steps_a_shell_notice_wakes() {
        let sid = "ses_root";
        let ctx = Ctx {
            session: sid.into(),
            cwd: "/workspace".into(),
            start: Some("msg_input".into()),
            caps: Caps::default(),
        };
        let step = |finish: &str| {
            ev(
                "session.step.ended",
                json!({"sessionID": sid, "finish": finish, "tokens": {"input": 10, "output": 5, "reasoning": 0, "cache": {"read": 0, "write": 0}}}),
            )
        };
        let notice = || shell_notice(sid, "msg_notice", "sh_fast", true);
        let run = |events: Vec<Value>| {
            let mut st = TurnState::default();
            let events = [
                vec![delivered(sid, "msg_input")],
                background_shell(sid, "sh_fast"),
                vec![step("tool-calls")],
                events,
                vec![succeeded(sid)],
            ]
            .concat();
            let (_, terminal) = fold_all(&mut st, &ctx, &events);
            assert_eq!(terminal, Some("succeeded"));
            assert!(!pending(&st));
            st.usage_turn.unwrap()
        };
        // 2.3.1's order: the notice is queued after the second step took its input, so a third step answers it.
        let late = run(vec![
            notice(),
            step("stop"),
            delivered(sid, "msg_notice"),
            step("stop"),
        ]);
        assert_eq!(late[..2], [30, 15]);
        // Queued before the second step took its input, the notice is answered by that step.
        let early = run(vec![notice(), delivered(sid, "msg_notice"), step("stop")]);
        assert_eq!(early[..2], [20, 10]);
    }

    /// turn.test.ts "streams resumed turns after background shells finish" (2.3.1, #64262): a prompt whose turn ends
    /// with a background shell running hands off; the turn the shell's notice wakes is streamed. A second shell whose
    /// notice is queued in its own turn wakes the session after it, and that turn is streamed too. The next prompt
    /// inherits the shells of the turn before it.
    #[test]
    fn streams_turns_woken_by_background_shells() {
        let sid = "ses_root";
        let prompt = |start: &str| Ctx {
            session: sid.into(),
            cwd: "/workspace".into(),
            start: Some(start.into()),
            caps: Caps::default(),
        };
        let turn = |inbox: &str, events: Vec<Value>| {
            [vec![delivered(sid, inbox)], events, vec![succeeded(sid)]].concat()
        };
        let chunks = |updates: &[Value]| -> Vec<(String, String)> {
            updates
                .iter()
                .filter(|u| s(u, "sessionUpdate") == "agent_message_chunk")
                .map(|u| {
                    (
                        s(u, "messageId").to_string(),
                        u.pointer("/content/text")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                    )
                })
                .collect()
        };
        let mut streamed = vec![];

        // "first": the turn ends while its shell runs, so the prompt hands off to a follower.
        let ctx = prompt("msg_first");
        let mut st = TurnState::default();
        let (_, terminal) = fold_all(
            &mut st,
            &ctx,
            &turn("msg_first", background_shell(sid, "sh_first")),
        );
        assert_eq!(terminal, Some("succeeded"));
        assert!(pending(&st));
        let follower = Ctx {
            start: None,
            ..ctx.clone()
        };
        let mut st = TurnState {
            started: false,
            ..st
        };
        let woken = [
            vec![shell_notice(sid, "msg_notice_first", "sh_first", true)],
            turn(
                "msg_notice_first",
                vec![text_delta(sid, "msg_reaction_1", "first reaction")],
            ),
        ]
        .concat();
        let mut stopped = false;
        for e in &woken {
            assert!(!stopped, "the follower stops at the woken turn's end");
            let (updates, terminal) = fold_all(&mut st, &follower, std::slice::from_ref(e));
            streamed.extend(updates);
            stopped = terminal.is_some() && !pending(&st);
        }
        assert!(stopped);

        // "second": the next prompt inherits the (now empty) shells; its shell's notice is queued as the turn ends and
        // wakes the session afterwards.
        let mut st = inherit(&st);
        assert!(st.shells.is_empty() && !st.started);
        let ctx = prompt("msg_second");
        let (_, terminal) = fold_all(
            &mut st,
            &ctx,
            &turn(
                "msg_second",
                [
                    background_shell(sid, "sh_second"),
                    vec![shell_notice(sid, "msg_notice_second", "sh_second", true)],
                ]
                .concat(),
            ),
        );
        assert_eq!(terminal, Some("succeeded"));
        assert_eq!(
            st.shells,
            HashMap::from([(
                "sh_second".to_string(),
                Some("msg_notice_second".to_string())
            )])
        );
        // A prompt taking over from the follower keeps waiting on the shell.
        assert_eq!(inherit(&st).shells, st.shells);
        let follower = Ctx {
            start: None,
            ..ctx.clone()
        };
        let mut st = TurnState {
            started: false,
            ..st
        };
        let (updates, terminal) = fold_all(
            &mut st,
            &follower,
            &turn(
                "msg_notice_second",
                vec![text_delta(sid, "msg_reaction_2", "second reaction")],
            ),
        );
        streamed.extend(updates);
        assert_eq!(terminal, Some("succeeded"));
        assert!(!pending(&st));

        assert_eq!(
            chunks(&streamed),
            [
                ("msg_reaction_1".to_string(), "first reaction".to_string()),
                ("msg_reaction_2".to_string(), "second reaction".to_string())
            ]
        );
    }

    #[test]
    fn elicitation_schema_and_answer() {
        let form = json!({"id": "f", "sessionID": "ses_1", "title": "Q", "metadata": {"kind": "question"}, "fields": [
            {"key": "q0", "type": "string", "options": [{"value": "Bun", "label": "Bun"}]},
            {"key": "q1", "type": "multiselect", "custom": true, "options": [{"value": "Fast", "label": "Fast"}]},
        ]});
        let caps = Caps {
            form_elicitation: true,
            ..Default::default()
        };
        let schema = form_schema(&form, caps).unwrap();
        assert!(schema["properties"]["q1_custom"].is_object());
        assert!(form_schema(&form, Caps::default()).is_none());
        let a = form_answer(
            &form,
            &json!({"q0": "Bun", "q1": ["Fast"], "q1_custom": "Small"}),
        )
        .unwrap();
        assert_eq!(a, json!({"q0": "Bun", "q1": ["Fast", "Small"]}));
    }
}
