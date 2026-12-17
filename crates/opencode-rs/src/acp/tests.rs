//! Unit tests for the ACP agent: event folding, replay, forms and the JSON-RPC loop.
use super::content::prepare;
use super::elicitation::{form_answer, form_schema, permission_params};
use super::protocol::{Change, Selection, available_commands, config_options, resolve_change};
use super::turn::pending;
use super::turn::{Child, Ctx, Out, Tracked, fold, inherit, project_child};
use super::*;

mod more;
mod more2;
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

const PATCH: &str = "*** Begin Patch\n*** Update File: b.py\n@@\n def f():\n-    x = 1\n+    x = 2\n     return x\n*** Update File: e.py\n@@\n     a = 1\n-    b = 2\n+    b = 3\n     c = 3\n*** Add File: c.txt\n+hello\n*** Delete File: gone.txt\n*** End Patch";

fn file(file: &str, patch: &str, status: &str) -> Value {
    json!({"file": file, "patch": patch, "status": status, "additions": 1, "deletions": 1})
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
fn fold_all(st: &mut TurnState, ctx: &Ctx, events: &[Value]) -> (Vec<Value>, Option<&'static str>) {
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
