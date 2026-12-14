//! Unit tests for the ACP agent: event folding, replay, forms and the JSON-RPC loop.

use super::content::prepare;
use super::elicitation::{form_answer, form_schema, permission_params};
use super::protocol::{Change, Selection, available_commands, config_options, resolve_change};
use super::turn::pending;
use super::turn::{Child, Ctx, Out, Tracked, fold, inherit, project_child};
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
    let update =
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "call_1", "status": "completed"});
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
