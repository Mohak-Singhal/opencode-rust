//! Unit tests for `opencode run`.

use super::target::relative;
use super::tool_display::tool_inline_info;
use super::*;

// noninteractive.ts (2.3.1, #64343): a cancelled run does not wait on image or Code Mode jobs.
#[test]
fn cancel_does_not_wait_on_image_or_codemode_jobs() {
    let job = |kind: &str| json!({"id": format!("job_{kind}"), "kind": kind});
    assert!(only_uncancellable(&[job("image")]));
    assert!(only_uncancellable(&[job("codemode"), job("image")]));
    assert!(!only_uncancellable(&[job("codemode"), job("shell")]));
    // 2.4.1 (#63666): nor on video jobs.
    assert!(only_uncancellable(&[job("video")]));
    assert!(only_uncancellable(&[
        job("video"),
        job("image"),
        job("codemode")
    ]));
    assert!(!only_uncancellable(&[job("video"), job("subagent")]));
    assert!(!only_uncancellable(&[job("subagent")]));
    assert!(!only_uncancellable(&[]));
}

/// Read envelopes of both releases render: 2.3.0's `text-page`, utf8 `file` and `list-page`, 2.3.1's `text` and
/// `directory`.
#[test]
fn read_display_text_reads_old_and_new_shapes() {
    for (envelope, shown) in [
        (
            r#"{"type":"text-page","content":"a\nb","mime":"text/plain","offset":1,"truncated":false}"#,
            "a\nb",
        ),
        (
            r#"{"type":"file","uri":"file:///x","content":"whole","encoding":"utf8","mime":"text/plain"}"#,
            "whole",
        ),
        (
            r#"{"type":"list-page","entries":[{"path":"src/","type":"directory"},{"path":"a.ts","type":"file"}],"truncated":false}"#,
            "src/\na.ts",
        ),
        (
            r#"{"type":"text","content":"a\nb","offset":1,"lineCount":2}"#,
            "a\nb",
        ),
        (
            r#"{"type":"directory","entries":["src/","a.ts"],"next":3}"#,
            "src/\na.ts",
        ),
    ] {
        assert_eq!(
            read_display_text(envelope).as_deref(),
            Some(shown),
            "{envelope}"
        );
    }
    assert_eq!(
        read_display_text(
            r#"{"type":"media","uri":"file:///p.png","mime":"image/png","name":"p.png"}"#
        ),
        None
    );
    assert_eq!(read_display_text("Read file a, lines 1-1\n1: x"), None);
}

#[test]
fn model_refs() {
    let m = parse_model("openrouter/openai/gpt-5#high").unwrap();
    assert_eq!(
        (m.provider_id.as_str(), m.id.as_str(), m.variant.as_deref()),
        ("openrouter", "openai/gpt-5", Some("high"))
    );
    for bad in ["gpt", "/x", "a/", "a/b#", "a#x/b", "a/b#c#d"] {
        assert_eq!(
            parse_model(bad).err().unwrap().to_string(),
            format!("Invalid model reference: {bad}")
        );
    }
}

#[test]
fn message_merging() {
    assert_eq!(
        merge_input(Some("from args".into()), Some("from stdin".into())).unwrap(),
        "from args\nfrom stdin"
    );
    assert_eq!(merge_input(None, Some(String::new())), None);
    assert!(is_binary(&[0, 1]));
    assert!(!is_binary(b"hello\n"));
}

#[test]
fn worktree_subfolders() {
    // `path.relative` joins with the platform separator.
    let sep = |s: &str| s.replace('/', std::path::MAIN_SEPARATOR_STR);
    assert_eq!(relative("/p", "/p"), "");
    assert_eq!(relative("/p", "/p/a/b"), sep("a/b"));
    assert_eq!(relative("/p/a", "/p/b"), sep("../b"));
    assert_eq!(relative("/p", "/q"), sep("../q"));
}

fn outcome(id: &str, outcome: &'static str, error: Option<Value>) -> Outcome {
    Outcome {
        id: id.into(),
        outcome,
        error,
    }
}

#[test]
fn final_errors() {
    let idle = |id: &str, outcome: &str| json!({"type": "idle", "id": id, "outcome": outcome});
    let run = |messages: Vec<Value>, background: bool| Projected {
        found: true,
        messages,
        background,
    };
    let failure = json!({"type": "unknown", "message": "Cancelled a request for input this run cannot answer: X"});
    assert_eq!(
        final_error(&run(vec![], false), Some(&failure), &[]),
        Some(failure)
    );
    assert_eq!(
        final_error(
            &Projected {
                found: false,
                messages: vec![],
                background: false
            },
            None,
            &[]
        ),
        Some(json!({"type": "unknown", "message": "Prompt was not promoted"}))
    );
    assert_eq!(
        final_error(&run(vec![], false), None, &[]),
        Some(json!({"type": "unknown", "message": "Session ended without a recorded outcome"}))
    );
    assert_eq!(
        final_error(
            &run(
                vec![idle("msg_1", "succeeded"), idle("msg_2", "failed")],
                false
            ),
            None,
            &[]
        ),
        None
    );
    // With a background wait, every idle marker counts.
    assert_eq!(
        final_error(
            &run(
                vec![idle("msg_1", "succeeded"), idle("msg_2", "failed")],
                true
            ),
            None,
            &[]
        ),
        Some(json!({"type": "unknown", "message": "Session failed"}))
    );
    let err = json!({"type": "provider", "message": "boom"});
    assert_eq!(
        final_error(
            &run(vec![idle("msg_1", "failed")], false),
            None,
            &[outcome("msg_1", "failed", Some(err.clone()))]
        ),
        Some(err)
    );
    assert_eq!(
        final_error(&run(vec![idle("msg_1", "interrupted")], false), None, &[]),
        Some(json!({"type": "aborted", "message": "Session interrupted"}))
    );
    // Without stored markers, the live outcomes decide.
    assert_eq!(
        final_error(
            &run(vec![], false),
            None,
            &[outcome("msg_1", "succeeded", None)]
        ),
        None
    );
}

#[test]
fn terminal_outcomes() {
    let e = json!({"id": "evt_1", "type": "session.execution.interrupted", "data": {"sessionID": "ses_1", "reason": "user"}});
    let o = terminal_outcome(&e).unwrap();
    assert_eq!((o.id.as_str(), o.outcome), ("msg_1", "interrupted"));
    assert_eq!(
        o.error,
        Some(json!({"type": "aborted", "message": "Session interrupted: user"}))
    );
    assert!(
        terminal_outcome(&json!({"id": "evt_2", "type": "session.step.ended", "data": {}}))
            .is_none()
    );
}

#[test]
fn inline_info() {
    let tool = json!({"name": "bash", "state": {"status": "completed", "input": {"command": "ls"}, "content": [{"type": "text", "text": "a\n"}, {"type": "text", "text": "status"}]}});
    let i = tool_inline_info(&tool, "/w");
    assert_eq!(
        (i.icon.as_str(), i.title.as_str(), i.body.as_deref()),
        ("$", "ls", Some("a"))
    );
    let read = json!({"name": "read", "state": {"status": "completed", "input": {"filePath": "/w/src/a.rs", "offset": 2}}});
    let i = tool_inline_info(&read, "/w");
    assert_eq!(
        (i.title.as_str(), i.description.as_deref()),
        ("Read src/a.rs", Some("[filePath=/w/src/a.rs, offset=2]"))
    );
    let grep = json!({"name": "grep", "state": {"status": "completed", "input": {"pattern": "x", "path": "/w/src"}, "metadata": {"matches": 1}}});
    assert_eq!(
        tool_inline_info(&grep, "/w").description.as_deref(),
        Some("in src · 1 match")
    );
    let other = json!({"name": "mcp_x", "state": {"status": "completed", "input": {}}});
    assert_eq!(tool_inline_info(&other, "/w").title, "mcp_x Unknown");
}
