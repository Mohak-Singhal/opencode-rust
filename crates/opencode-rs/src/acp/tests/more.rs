use super::*;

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
