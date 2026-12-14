//! The turn engine (`acp/turn.ts`, `acp/translate.ts`): folding server events into ACP session updates,
//! routing child-session updates and tracking a prompt turn until it ends.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};

use super::diffs::with_completed_diffs;
use super::protocol::{Caps, R, s};
use super::tools::{completed_update, error_update, pending_tool_call, running_update};
use super::{AcpError, compaction_update, with_update};

#[derive(Clone)]
pub(super) struct Child {
    pub(super) id: String,
    pub(super) parent: String,
    pub(super) depth: i64,
    pub(super) title: Option<String>,
    /// The prompt (start ID) whose turn created the child, inherited by its descendants.
    pub(super) turn_id: Option<String>,
}

#[derive(Clone)]
pub(super) struct Tracked {
    pub(super) session: String,
    pub(super) id: String,
    pub(super) name: String,
    pub(super) input: Value,
    pub(super) metadata: Value,
}

#[derive(Clone, Default)]
pub(super) struct TurnState {
    pub(super) started: bool,
    pub(super) tools: HashMap<String, Tracked>,
    pub(super) retries: HashMap<String, Value>,
    pub(super) compactions: HashMap<String, (String, Value)>,
    pub(super) children: HashMap<String, Child>,
    /// Children created during the turn that have not ended yet (`openChildren`).
    pub(super) open_children: HashSet<String>,
    /// Background shells that will wake their session, with the inbox ID of their notice once it is queued
    /// (`shells`, 2.3.1).
    pub(super) shells: HashMap<String, Option<String>>,
    pub(super) asks: HashSet<String>,
    pub(super) finish: Option<String>,
    pub(super) usage_turn: Option<[i64; 5]>,
    pub(super) usage_last: Option<[i64; 5]>,
    pub(super) step_error: Option<Value>,
    pub(super) execution_error: Option<Value>,
}

pub(super) enum Out {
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
pub(super) struct Ctx {
    pub(super) session: String,
    pub(super) cwd: String,
    /// The prompt's start ID; none for a background follower, which streams every root turn.
    pub(super) start: Option<String>,
    pub(super) caps: Caps,
}

/// `projectChild`: without the child capability, only children of this prompt's turn are projected as session
/// updates.
pub(super) fn project_child(ctx: &Ctx, child: &Child) -> bool {
    !ctx.caps.child_updates && ctx.start.is_some() && child.turn_id == ctx.start
}

pub(super) fn child_meta(c: &Child) -> Value {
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
pub(super) fn parse_steering(params: &Value) -> R<(String, Vec<Value>)> {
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

type Folded = (Vec<Out>, Option<&'static str>);

/// A `session.created` event: tracks a child session that descends from the turn's session.
fn fold_session_created(st: &mut TurnState, data: &Value, ctx: &Ctx) -> Folded {
    let Some(parent) = data.get("parentID").and_then(Value::as_str) else {
        return (vec![], None);
    };
    let parent_child = st.children.get(parent).cloned();
    if parent_child.is_none() && parent != ctx.session {
        return (vec![], None);
    }
    let c = Child {
        id: s(data, "sessionID").into(),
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

/// An event of a child session: status changes for its execution, anything else becomes session output.
fn fold_child_event(
    st: &mut TurnState,
    c: &Child,
    ty: &str,
    data: &Value,
    event: &Value,
    ctx: &Ctx,
) -> Folded {
    match ty {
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
        _ => (session_event(st, ty, data, event, ctx, Some(c)), None),
    }
}

/// `fold(state, event)` → outputs and an optional terminal.
pub(super) fn fold(st: &mut TurnState, event: &Value, ctx: &Ctx) -> Folded {
    let ty = s(event, "type");
    let data = event.get("data").cloned().unwrap_or(Value::Null);
    if ty == "session.created" {
        return fold_session_created(st, &data, ctx);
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
        return fold_child_event(st, c, ty, &data, event, ctx);
    }
    fold_root_event(st, ty, &data, event, ctx)
}

/// An event of the turn's own session: step bookkeeping and the terminal execution events.
fn fold_root_event(st: &mut TurnState, ty: &str, data: &Value, event: &Value, ctx: &Ctx) -> Folded {
    match ty {
        "session.step.started" => {
            st.step_error = None;
            (session_event(st, ty, data, event, ctx, None), None)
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
        _ => (session_event(st, ty, data, event, ctx, None), None),
    }
}

/// What a prompt inherits from the turn before it (`open`): its children, open children and background shells.
pub(super) fn inherit(previous: &TurnState) -> TurnState {
    TurnState {
        children: previous.children.clone(),
        open_children: previous.open_children.clone(),
        shells: previous.shells.clone(),
        ..Default::default()
    }
}

/// `pending`: whether work that outlives the turn, such as a background child or shell, can still wake the session.
pub(super) fn pending(st: &TurnState) -> bool {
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

/// One live session event with what its handlers share.
struct SessionEvent<'a> {
    ty: &'a str,
    data: &'a Value,
    event: &'a Value,
    ctx: &'a Ctx,
    child: Option<&'a Child>,
    /// The session the event belongs to (the child's, or the turn's own).
    sid: String,
    /// Whether compaction goes out as the standard updates.
    standard: bool,
}

impl SessionEvent<'_> {
    fn send(&self, u: Value) -> Vec<Out> {
        route(self.ctx, self.child, u)
    }

    fn tool_key(&self, id: &str) -> String {
        format!("{}:{id}", s(self.data, "sessionID"))
    }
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
    let ev = SessionEvent {
        ty,
        data,
        event,
        ctx,
        child,
        sid,
        standard: ctx.caps.compaction && (child.is_none() || ctx.caps.child_updates),
    };
    let sid = ev.sid.clone();
    let standard = ev.standard;
    let send = |u: Value| ev.send(u);
    match ty {
        "session.step.started" => {
            if st.retries.remove(&sid).is_none() {
                return vec![];
            }
            send(json!({"sessionUpdate": "session_info_update", "_meta": {"opencode/retry": null}}))
        }
        "session.retry.scheduled" => event_retry_scheduled(st, &ev),

        "session.compaction.started" | "session.compaction.ended" | "session.compaction.failed" => {
            event_compaction(st, &ev)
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
        "session.tool.input.started" => event_tool_input_started(st, &ev),

        "session.tool.called" => event_tool_called(st, &ev),

        "session.tool.progress" => event_tool_progress(st, &ev),

        "session.tool.success" => event_tool_success(st, &ev),

        "session.tool.failed" => event_tool_failed(st, &ev),

        _ => vec![],
    }
}

fn event_retry_scheduled(st: &mut TurnState, ev: &SessionEvent) -> Vec<Out> {
    let data = ev.data;
    let sid = ev.sid.clone();
    let at = data.get("at").and_then(Value::as_i64).unwrap_or(0);
    let retry = json!({
        "attempt": data.get("attempt"),
        "nextRetryAt": chrono::DateTime::from_timestamp_millis(at).map(|d| d.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()).unwrap_or_default(),
        "error": data.get("error"),
    });
    st.retries.insert(sid, retry.clone());
    ev.send(json!({"sessionUpdate": "session_info_update", "_meta": {"opencode/retry": retry}}))
}

fn event_compaction(st: &mut TurnState, ev: &SessionEvent) -> Vec<Out> {
    let ty = ev.ty;
    let data = ev.data;
    let event = ev.event;
    let sid = ev.sid.clone();
    let standard = ev.standard;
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
            ev.send(compaction_update(
                "started", &id, &reason, None, None, standard,
            ))
        }
        "session.compaction.ended" => match st.compactions.remove(&sid) {
            None => vec![],
            Some((id, _)) => ev.send(compaction_update(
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
                out.extend(ev.send(compaction_update(
                    "started", &id, &reason, None, None, standard,
                )));
            }
            out.extend(ev.send(compaction_update(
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

fn event_tool_input_started(st: &mut TurnState, ev: &SessionEvent) -> Vec<Out> {
    let data = ev.data;
    let ctx = ev.ctx;
    let id = s(data, "id");
    st.tools.insert(
        ev.tool_key(id),
        Tracked {
            session: s(data, "sessionID").into(),
            id: id.into(),
            name: s(data, "name").into(),
            input: json!({}),
            metadata: json!({}),
        },
    );
    ev.send(with_update(
        "tool_call",
        pending_tool_call(id, s(data, "name"), &json!({}), None, &ctx.cwd),
    ))
}

fn event_tool_called(st: &mut TurnState, ev: &SessionEvent) -> Vec<Out> {
    let data = ev.data;
    let ctx = ev.ctx;
    let id = s(data, "id");
    let k = ev.tool_key(id);
    let mut t = st.tools.get(&k).cloned().unwrap_or(Tracked {
        session: s(data, "sessionID").into(),
        id: id.into(),
        name: "tool".into(),
        input: json!({}),
        metadata: json!({}),
    });
    t.input = data.get("input").cloned().unwrap_or(json!({}));
    st.tools.insert(k, t.clone());
    ev.send(with_update(
        "tool_call_update",
        running_update(id, &t.name, &t.input, &ctx.cwd),
    ))
}

fn event_tool_progress(st: &mut TurnState, ev: &SessionEvent) -> Vec<Out> {
    let data = ev.data;
    let ctx = ev.ctx;
    let id = s(data, "id");
    let k = ev.tool_key(id);
    let Some(t) = st.tools.get_mut(&k) else {
        return vec![];
    };
    t.metadata = data.get("metadata").cloned().unwrap_or(json!({}));
    let t = t.clone();
    ev.send(with_update(
        "tool_call_update",
        running_update(id, &t.name, &t.input, &ctx.cwd),
    ))
}

fn event_tool_success(st: &mut TurnState, ev: &SessionEvent) -> Vec<Out> {
    let data = ev.data;
    let ctx = ev.ctx;
    let sid = ev.sid.clone();
    let id = s(data, "id");
    let t = st.tools.remove(&ev.tool_key(id)).unwrap_or(Tracked {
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
    ev.send(with_completed_diffs(
        update,
        &t.name,
        &t.input,
        data.get("metadata"),
        &ctx.cwd,
    ))
}

fn event_tool_failed(st: &mut TurnState, ev: &SessionEvent) -> Vec<Out> {
    let data = ev.data;
    let ctx = ev.ctx;
    let sid = ev.sid.clone();
    let id = s(data, "id");
    let t = st.tools.remove(&ev.tool_key(id)).unwrap_or(Tracked {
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
    ev.send(with_update(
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

pub(super) fn abandon(st: &mut TurnState, ctx: &Ctx) -> Vec<Out> {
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
