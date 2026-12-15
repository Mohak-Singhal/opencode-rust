//! ACP session-event handlers (split from `turn` for size): retry,
//! compaction, and tool lifecycle events folded into session updates.

use serde_json::{Value, json};

use super::super::diffs::with_completed_diffs;
use super::super::protocol::s;
use super::super::tools::{completed_update, error_update, pending_tool_call, running_update};
use super::super::with_update;
use super::{Ctx, Out, SessionEvent, Tracked, TurnState, compaction_update, route};

pub(super) fn event_retry_scheduled(st: &mut TurnState, ev: &SessionEvent) -> Vec<Out> {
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

pub(super) fn event_compaction(st: &mut TurnState, ev: &SessionEvent) -> Vec<Out> {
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

pub(super) fn event_tool_input_started(st: &mut TurnState, ev: &SessionEvent) -> Vec<Out> {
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

pub(super) fn event_tool_called(st: &mut TurnState, ev: &SessionEvent) -> Vec<Out> {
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

pub(super) fn event_tool_progress(st: &mut TurnState, ev: &SessionEvent) -> Vec<Out> {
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

pub(super) fn event_tool_success(st: &mut TurnState, ev: &SessionEvent) -> Vec<Out> {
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

pub(super) fn event_tool_failed(st: &mut TurnState, ev: &SessionEvent) -> Vec<Out> {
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

pub(in super::super) fn abandon(st: &mut TurnState, ctx: &Ctx) -> Vec<Out> {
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
