use super::*;

/// `script-changes.test.ts` (2.4.1): a script's changes parse one per change, with or without a patch and counts.
#[test]
fn script_changes_parse_one_per_change() {
    let meta = serde_json::json!({"files": [
        {"file": "a.ts", "status": "modified", "additions": 1, "deletions": 1, "patch": "@@ -1 +1 @@\n-a\n+b\n"},
        {"file": "a.ts", "status": "modified", "additions": 2, "deletions": 0},
        {"file": "copy.txt", "status": "added"},
        {"file": "gone.bin", "status": "deleted"},
        {"file": "", "status": "added"},
        {"file": "x.ts", "status": "renamed"},
        "junk",
    ]});
    type ParsedChange = (String, String, String, Option<i64>, Option<i64>);
    let parsed: Vec<ParsedChange> = script_changes(&meta)
        .into_iter()
        .map(|f| (f.kind, f.path, f.patch, f.additions, f.deletions))
        .collect();
    assert_eq!(
        parsed,
        vec![
            (
                "update".into(),
                "a.ts".into(),
                "@@ -1 +1 @@\n-a\n+b\n".into(),
                Some(1),
                Some(1)
            ),
            (
                "update".into(),
                "a.ts".into(),
                String::new(),
                Some(2),
                Some(0)
            ),
            ("add".into(), "copy.txt".into(), String::new(), None, None),
            (
                "delete".into(),
                "gone.bin".into(),
                String::new(),
                None,
                None
            ),
        ]
    );
}

/// "a change without its diff shows its counts, or only its path".
#[test]
fn a_change_without_its_diff_shows_its_counts() {
    let text = |additions: Option<i64>, deletions: Option<i64>| {
        let file = PatchFile {
            kind: "update".into(),
            path: "a".into(),
            patch: String::new(),
            additions,
            deletions,
        };
        change_counts(&file).map(|(a, d, unit)| {
            [a, d]
                .into_iter()
                .filter(|p| !p.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
                + unit
        })
    };
    assert_eq!(text(Some(2), Some(0)).as_deref(), Some("+2 lines"));
    assert_eq!(text(None, Some(40)).as_deref(), Some("-40 lines"));
    assert_eq!(text(None, Some(1)).as_deref(), Some("-1 line"));
    assert_eq!(text(Some(5), Some(1)).as_deref(), Some("+5 -1 lines"));
    assert_eq!(text(Some(0), Some(0)), None);
    assert_eq!(text(None, None), None);
}

// session-turn.test.ts (2.3.0, #63321; 2.3.1 dropped the time to first token, #63759): throughput from the first
// streamed token.
fn turn_messages(first: serde_json::Value, last: serde_json::Value) -> Vec<Message> {
    serde_json::from_value(serde_json::json!([
            {"id": "user-1", "type": "user", "text": "go", "time": {"created": 1000}},
            {"id": "assistant-1", "type": "assistant", "time": first, "tokens": {"input": 0, "output": 20, "reasoning": 5, "cache": {"read": 0, "write": 0}}},
            {"id": "assistant-2", "type": "assistant", "time": last, "tokens": {"input": 0, "output": 30, "reasoning": 10, "cache": {"read": 0, "write": 0}}},
        ]))
        .unwrap()
}

#[test]
fn measures_decode_throughput_from_the_first_streamed_token() {
    let messages = turn_messages(
        serde_json::json!({"created": 6000, "firstToken": 8000, "streamed": 10000, "completed": 20000}),
        serde_json::json!({"created": 24000, "firstToken": 25000, "streamed": 28000, "completed": 31000}),
    );
    // 65 tokens over the 5s the provider spent streaming them, not the 10s that include waiting for the first.
    assert_eq!(turn_tps(&messages[2], &messages), Some(13.0));
}

#[test]
fn falls_back_to_the_request_window_for_steps_recorded_without_a_first_token() {
    let messages = turn_messages(
        serde_json::json!({"created": 6000, "streamed": 10000, "completed": 20000}),
        serde_json::json!({"created": 24000, "firstToken": 25000, "streamed": 28000, "completed": 31000}),
    );
    // The old step counts its 4s request window, the new one its 3s decode window.
    assert_eq!(turn_tps(&messages[2], &messages), Some(65.0 / 7.0));
    let messages = turn_messages(
        serde_json::json!({"created": 6000, "streamed": 10000, "completed": 20000}),
        serde_json::json!({"created": 24000, "streamed": 30000, "completed": 31000}),
    );
    assert_eq!(turn_tps(&messages[2], &messages), Some(6.5));
}

// session-shell-stopped.test.tsx (2.3.0, #62977): a stopped call's output shows like a finished call's, then the
// notice once.
#[test]
fn a_stopped_shell_call_shows_its_output_then_the_notice() {
    let notice = "[full output saved to /tmp/sh_stopped.out]\n\nCommand interrupted by the user (shell ID: sh_stopped).";
    let part: ToolPart = serde_json::from_value(serde_json::json!({
            "type": "tool", "id": "call-stopped", "name": "shell", "time": {"created": 1, "completed": 2},
            "state": {"status": "error", "input": {"command": "seq-stopped"},
                "error": {"type": "tool.execution", "message": format!("step 1\nstep 2\n\n{notice}")},
                "metadata": {"interrupted": true, "truncated": false, "shellID": "sh_stopped", "notice": notice}},
        }))
        .unwrap();
    let metadata = part.state.metadata.clone().unwrap();
    assert_eq!(
        stopped_shell(&part, &metadata),
        Some(("step 1\nstep 2".to_string(), notice.to_string()))
    );
    // A plugin that rewrote the error gets it shown as is.
    let mut rewritten = part.clone();
    rewritten.state.error.as_mut().unwrap().message = "rewritten by a plugin".into();
    assert_eq!(stopped_shell(&rewritten, &metadata), None);
    let mut plain = metadata.clone();
    plain.as_object_mut().unwrap().remove("interrupted");
    assert_eq!(stopped_shell(&part, &plain), None);
}

#[test]
fn shell_collapse() {
    let (i, o, of) = collapse_shell("$ ls", "a\nb\nc", 10, 200);
    assert_eq!((i.as_str(), o.as_str(), of), ("$ ls", "a\nb\nc", false));
    let out: String = (0..30)
        .map(|i| format!("line{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let (_, o, of) = collapse_shell("$ ls", &out, 10, 2000);
    assert!(of);
    assert!(o.starts_with("(23 earlier lines)"), "{o}");
    assert_eq!(o.lines().count(), 8);
}

#[test]
fn rows_group() {
    let msgs: Vec<Message> = serde_json::from_value(serde_json::json!([
            {"id":"msg_1","type":"user","text":"hi","time":{"created":1}},
            {"id":"msg_2","type":"assistant","agent":"build","model":{"id":"m","providerID":"p"},"time":{"created":2,"completed":5},"finish":"stop",
             "content":[
                {"type":"reasoning","text":"think","time":{"created":2,"completed":3}},
                {"type":"tool","id":"t1","name":"read","state":{"status":"completed","input":{"path":"a"},"content":[{"type":"text","text":"x"}]},"time":{"created":3}},
                {"type":"tool","id":"t2","name":"grep","state":{"status":"completed","input":{"pattern":"a"},"content":[{"type":"text","text":"x"}]},"time":{"created":3}},
                {"type":"text","text":"done"}
             ]}
        ]))
        .unwrap();
    let rows = build_rows(
        &msgs,
        &HashSet::new(),
        &[],
        false,
        "medium",
        &HashSet::new(),
    );
    assert_eq!(rows.len(), 5, "{rows:?}");
    assert!(matches!(
        rows[1],
        Row::Group {
            kind: GroupKind::Reasoning,
            completed: true,
            ..
        }
    ));
    assert!(
        matches!(&rows[2], Row::Group { kind: GroupKind::Exploration, children, completed: true, .. } if children.len() == 2)
    );
    assert!(matches!(rows[4], Row::Entry(Entry::Footer(_))));
    let low = build_rows(&msgs, &HashSet::new(), &[], false, "low", &HashSet::new());
    assert!(matches!(
        low[1],
        Row::Group {
            kind: GroupKind::Activity,
            ..
        }
    ));
    assert_eq!(low.len(), 4);
}

/// Rows as `session-rows.test.ts` lists them: `message:<id>` / `footer:<id>`.
fn row_ids(msgs: serde_json::Value, inputs: &[&str]) -> Vec<String> {
    let msgs: Vec<Message> = serde_json::from_value(msgs).unwrap();
    let inputs: HashSet<String> = inputs.iter().map(|s| s.to_string()).collect();
    build_rows(&msgs, &inputs, &[], false, "medium", &HashSet::new())
        .into_iter()
        .map(|r| match r {
            Row::Entry(Entry::Message(id)) => format!("message:{id}"),
            Row::Entry(Entry::Footer(id)) => format!("footer:{id}"),
            other => format!("{other:?}"),
        })
        .collect()
}

fn failed(id: &str, kind: &str, message: &str) -> serde_json::Value {
    serde_json::json!({ "type": "idle", "id": id, "outcome": "failed", "error": { "type": kind, "message": message }, "time": { "created": 2 } })
}

fn step(id: &str, kind: &str, message: &str) -> serde_json::Value {
    serde_json::json!({ "type": "assistant", "id": id, "agent": "build", "model": { "id": "m", "providerID": "p" }, "content": [],
            "error": { "type": kind, "message": message }, "time": { "created": 1 } })
}

fn failed_compaction(reason: &str, kind: &str, message: &str) -> serde_json::Value {
    serde_json::json!({ "type": "compaction", "id": "compaction", "status": "failed", "reason": reason,
            "error": { "type": kind, "message": message }, "time": { "created": 2 } })
}

#[test]
fn shows_an_execution_failure_that_happened_before_any_step() {
    let user = |id: &str, text: &str| serde_json::json!({ "type": "user", "id": id, "text": text, "time": { "created": 1 } });
    let (k, m) = ("provider.no-route", "Model unavailable: opencode/gpt-5.5");
    let rows = row_ids(
        serde_json::json!([
            user("user", "Are you there?"),
            failed("idle", k, m),
            user("next", "Try again"),
            failed("idle-next", k, m)
        ]),
        &[],
    );
    assert_eq!(
        rows,
        [
            "message:user",
            "message:idle",
            "message:next",
            "message:idle-next"
        ]
    );
}

#[test]
fn shows_an_execution_failure_once_when_its_last_step_already_shows_the_error() {
    let (k, m) = ("provider.quota", "Insufficient account funds");
    assert_eq!(
        row_ids(
            serde_json::json!([step("assistant", k, m), failed("idle", k, m)]),
            &[]
        ),
        ["footer:assistant"]
    );
    assert_eq!(
        row_ids(
            serde_json::json!([failed_compaction("auto", k, m), failed("idle", k, m)]),
            &[]
        ),
        ["message:compaction"]
    );
}

#[test]
fn shows_an_execution_failure_that_differs_from_the_last_steps_error() {
    let rows = row_ids(
        serde_json::json!([
            step("assistant", "aborted", "Step interrupted"),
            failed("idle", "tool.execution", "Tool crashed")
        ]),
        &[],
    );
    assert_eq!(rows, ["footer:assistant", "message:idle"]);
    let rows = row_ids(
        serde_json::json!([
            failed_compaction("manual", "provider.timeout", "Compaction timed out"),
            failed("idle", "unknown", "Instructions could not be loaded")
        ]),
        &[],
    );
    assert_eq!(rows, ["message:compaction", "message:idle"]);
}

#[test]
fn keeps_an_execution_failure_in_place_ahead_of_the_prompt_it_left_pending() {
    let stranded = serde_json::json!({ "type": "user", "id": "stranded", "text": "Go", "time": { "created": 1 } });
    let model = serde_json::json!({ "type": "model-switched", "id": "model", "model": { "id": "other", "providerID": "provider" }, "time": { "created": 3 } });
    let idle = failed("idle", "unknown", "Instructions could not be loaded");
    let want = ["message:idle", "message:model", "message:stranded"];
    assert_eq!(
        row_ids(serde_json::json!([stranded, idle, model]), &["stranded"]),
        want
    );
    // A resync loads projected messages before pending input.
    assert_eq!(
        row_ids(serde_json::json!([idle, model, stranded]), &["stranded"]),
        want
    );
}

#[test]
fn labels() {
    let m = ModelRef {
        id: "x".into(),
        provider_id: "p".into(),
        variant: Some("high".into()),
    };
    assert_eq!(switch_label(&m, &[], None), "Switched model to p/x/high");
    assert_eq!(
        switch_label(
            &m,
            &[],
            Some(&ModelRef {
                id: "x".into(),
                provider_id: "p".into(),
                variant: None
            })
        ),
        "Switched variant to high"
    );
    assert_eq!(
        subagent_model_label("anthropic/claude#high", &[]),
        "anthropic/claude (high)"
    );
    assert_eq!(
        reasoning_title("**Inspecting PR**\n\nbody"),
        Some("Inspecting PR".into())
    );
}
