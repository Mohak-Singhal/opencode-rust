//! Unit tests.

use super::*;
use crate::api::types::*;
use crate::store::Store;
use crate::ui::text::*;
use serde_json::Value;
use serde_json::json;

const SID: &str = "ses_1";

fn ev(kind: &str, mut data: Value) -> Event {
    data["sessionID"] = json!(SID);
    Event {
        id: format!("evt_{}", crate::util::id_body(false)),
        created: 1000,
        kind: kind.into(),
        data,
        ..Default::default()
    }
}

fn models() -> Vec<ModelInfo> {
    vec![ModelInfo {
        id: "m1".into(),
        provider_id: "p".into(),
        name: "Mock Model".into(),
        ..Default::default()
    }]
}

fn status(store: &Store, turn: Option<&Turn>) -> Option<Status> {
    let models = models();
    derive(&Inputs {
        store,
        sid: SID,
        turn,
        models: &models,
        fallback_model: Some(&ModelRef {
            provider_id: "p".into(),
            id: "m1".into(),
            variant: None,
        }),
        cwd: Some("/work"),
        mcp_connecting: false,
        permission: false,
        question: false,
    })
}

fn phrase(store: &Store, turn: Option<&Turn>) -> String {
    status(store, turn)
        .map(|s| s.phase.phrase(0))
        .unwrap_or_else(|| "<idle>".into())
}

/// The row under the status (the shell command), if any.
fn detail(store: &Store, turn: Option<&Turn>) -> Option<String> {
    status(store, turn).and_then(|s| s.phase.detail().map(str::to_string))
}

const A: &str = "msg_a";

fn step(s: &mut Store) {
    s.apply(&ev("session.step.started", json!({"assistantMessageID":A,"agent":"build","model":{"id":"m1","providerID":"p"},"started":5})));
}

#[test]
fn prompt_lifecycle() {
    let mut s = Store::new("/work");
    assert_eq!(phrase(&s, None), "<idle>");
    // Enter: optimistic admission, request in flight.
    s.admit_prompt(SID, "msg_u", "hi", json!([]), "steer");
    let mut turn = Turn {
        started: 0,
        acked: None,
    };
    assert_eq!(phrase(&s, Some(&turn)), "Sending…");
    // Accepted and enqueued; the execution starts but the input is not taken yet (setup).
    turn.acked = Some(1);
    s.apply(&ev("session.inbox.enqueued", json!({"inboxID":"msg_u","item":{"type":"user","payload":{"text":"hi"},"delivery":"steer"}})));
    assert_eq!(phrase(&s, Some(&turn)), "Setting up…");
    s.apply(&ev("session.execution.started", json!({})));
    assert_eq!(phrase(&s, Some(&turn)), "Setting up…");
    // Input delivered: the request is assembled / out.
    s.apply(&ev("session.inbox.delivered", json!({"inboxID":"msg_u"})));
    assert_eq!(phrase(&s, Some(&turn)), "Waiting for Mock Model…");
    step(&mut s);
    assert_eq!(phrase(&s, Some(&turn)), "Waiting for Mock Model…");
    s.apply(&ev(
        "session.reasoning.started",
        json!({"assistantMessageID":A,"ordinal":0}),
    ));
    assert_eq!(phrase(&s, Some(&turn)), "Thinking…");
    // The thought's title, as the transcript's collapsed row would show it.
    s.apply(&ev(
        "session.reasoning.delta",
        json!({"assistantMessageID":A,"ordinal":0,"delta":"**Planning the tests**\n\nFirst"}),
    ));
    assert_eq!(phrase(&s, Some(&turn)), "Thinking: Planning the tests…");
    assert_eq!(detail(&s, Some(&turn)), None);
    s.apply(&ev(
        "session.reasoning.ended",
        json!({"assistantMessageID":A,"ordinal":0,"text":"hmm"}),
    ));
    s.apply(&ev(
        "session.text.started",
        json!({"assistantMessageID":A,"ordinal":0}),
    ));
    s.apply(&ev(
        "session.text.delta",
        json!({"assistantMessageID":A,"ordinal":0,"delta":"Let me run the tests."}),
    ));
    assert_eq!(phrase(&s, Some(&turn)), "Writing…");
    s.apply(&ev(
        "session.tool.input.started",
        json!({"assistantMessageID":A,"id":"t1","name":"bash"}),
    ));
    assert_eq!(phrase(&s, Some(&turn)), "Preparing shell command…");
    s.apply(&ev("session.tool.called", json!({"assistantMessageID":A,"id":"t1","input":{"command":"npm test\necho done"},"executed":true})));
    assert_eq!(phrase(&s, Some(&turn)), "Running shell…");
    assert_eq!(detail(&s, Some(&turn)).as_deref(), Some("npm test"));
    // Stream ends while the tool still runs.
    s.apply(&ev(
        "session.step.streamed",
        json!({"assistantMessageID":A}),
    ));
    assert_eq!(phrase(&s, Some(&turn)), "Running shell…");
    assert_eq!(detail(&s, Some(&turn)).as_deref(), Some("npm test"));
    s.apply(&ev(
        "session.tool.success",
        json!({"assistantMessageID":A,"id":"t1","content":[]}),
    ));
    assert_eq!(phrase(&s, Some(&turn)), "Waiting for Mock Model…");
    s.apply(&ev("session.step.ended", json!({"assistantMessageID":A,"finish":"tool-calls","tokens":{"input":100,"output":40,"reasoning":2}})));
    assert_eq!(phrase(&s, Some(&turn)), "Waiting for Mock Model…");
    assert_eq!(status(&s, Some(&turn)).unwrap().tokens, Some((42.0, false)));
    s.apply(&ev("session.execution.succeeded", json!({})));
    assert_eq!(phrase(&s, None), "<idle>");
}

#[test]
fn retry_compaction_and_attention() {
    let mut s = Store::new("/work");
    s.apply(&ev("session.execution.started", json!({})));
    step(&mut s);
    s.apply(&ev("session.retry.scheduled", json!({"assistantMessageID":A,"attempt":2,"at":5_000,"error":{"type":"x","message":"overloaded"}})));
    let st = status(&s, None).unwrap();
    assert_eq!(st.phase.phrase(0), "Retrying in 5s (attempt 2)…");
    assert_eq!(st.phase.phrase(4_200), "Retrying in 1s (attempt 2)…");
    assert_eq!(st.phase.phrase(6_000), "Retrying (attempt 2)…");
    assert!(st.phase.warning());
    // A new attempt clears the retry.
    step(&mut s);
    assert_eq!(phrase(&s, None), "Waiting for Mock Model…");
    s.apply(&ev(
        "session.step.ended",
        json!({"assistantMessageID":A,"finish":"stop"}),
    ));
    s.apply(&ev("session.compaction.started", json!({"reason":"auto"})));
    assert_eq!(phrase(&s, None), "Compacting…");
    s.apply(&ev(
        "session.compaction.ended",
        json!({"text":"summary","reason":"auto"}),
    ));
    assert_eq!(phrase(&s, None), "Waiting for Mock Model…");
    // Permission / form prompts win over everything.
    let models = models();
    let mut i = Inputs {
        store: &s,
        sid: SID,
        turn: None,
        models: &models,
        fallback_model: None,
        cwd: None,
        mcp_connecting: false,
        permission: true,
        question: false,
    };
    assert_eq!(derive(&i).unwrap().phase, Phase::Permission);
    i.permission = false;
    i.question = true;
    assert_eq!(
        derive(&i).unwrap().phase.phrase(0),
        "Waiting for your answer…"
    );
}

#[test]
fn setup_mcp_and_subagent_and_parallel_tools() {
    let mut s = Store::new("/work");
    s.apply(&ev("session.inbox.enqueued", json!({"inboxID":"msg_u","item":{"type":"user","payload":{"text":"hi"},"delivery":"steer"}})));
    s.apply(&ev("session.execution.started", json!({})));
    let models = models();
    let i = Inputs {
        store: &s,
        sid: SID,
        turn: None,
        models: &models,
        fallback_model: None,
        cwd: None,
        mcp_connecting: true,
        permission: false,
        question: false,
    };
    assert_eq!(
        derive(&i).unwrap().phase.phrase(0),
        "Connecting to MCP servers…"
    );
    s.apply(&ev("session.inbox.delivered", json!({"inboxID":"msg_u"})));
    step(&mut s);
    s.apply(&ev(
        "session.tool.input.started",
        json!({"assistantMessageID":A,"id":"t1","name":"task"}),
    ));
    s.apply(&ev("session.tool.called", json!({"assistantMessageID":A,"id":"t1","input":{"agent":"explore","description":"Find the config loader"}})));
    assert_eq!(
        phrase(&s, None),
        "Running Explore subagent: Find the config loader…"
    );
    s.apply(&ev(
        "session.tool.input.started",
        json!({"assistantMessageID":A,"id":"t2","name":"read"}),
    ));
    s.apply(&ev(
        "session.tool.called",
        json!({"assistantMessageID":A,"id":"t2","input":{"path":"/work/src/main.rs"}}),
    ));
    assert_eq!(phrase(&s, None), "Reading src/main.rs… (+1 more)");
    // Old completed turns before an idle marker do not leak into the current run.
    s.apply(&ev(
        "session.execution.interrupted",
        json!({"reason":"user"}),
    ));
    assert_eq!(phrase(&s, None), "<idle>");
    s.apply(&ev("session.execution.started", json!({})));
    assert_eq!(phrase(&s, None), "Waiting for Mock Model…");
    assert_eq!(status(&s, None).unwrap().tokens, None);
}

#[test]
fn user_shell_and_estimates() {
    let mut s = Store::new("/work");
    let turn = Turn {
        started: 0,
        acked: Some(1),
    };
    s.apply(&ev(
        "session.shell.started",
        json!({"shell":{"id":"sh_1","command":"sleep 5","status":"running"}}),
    ));
    assert_eq!(phrase(&s, Some(&turn)), "Running shell…");
    assert_eq!(detail(&s, Some(&turn)).as_deref(), Some("sleep 5"));
    s.apply(&ev("session.execution.started", json!({})));
    step(&mut s);
    s.apply(&ev(
        "session.text.started",
        json!({"assistantMessageID":A,"ordinal":0}),
    ));
    s.apply(&ev(
        "session.text.delta",
        json!({"assistantMessageID":A,"ordinal":0,"delta":"x".repeat(400)}),
    ));
    assert_eq!(status(&s, Some(&turn)).unwrap().tokens, Some((100.0, true)));
}

#[test]
fn formatting() {
    assert_eq!(format_elapsed(0), "0s");
    assert_eq!(format_elapsed(12_999), "12s");
    assert_eq!(format_elapsed(65_000), "1m 05s");
    assert_eq!(format_elapsed(3_600_000 + 3 * 60_000 + 9_000), "1h 03m");
    assert_eq!(format_elapsed(-5), "0s");
    assert_eq!(format_tokens(950.0), "950");
    assert_eq!(format_tokens(1000.0), "1k");
    assert_eq!(format_tokens(1234.0), "1.2k");
    assert_eq!(format_tokens(12_345.0), "12.3k");
    assert_eq!(format_tokens(123_456.0), "123k");
    assert_eq!(format_tokens(3_400_000.0), "3.4M");
}

fn text(l: &SLine) -> String {
    l.segs.iter().map(|s| s.text.as_str()).collect()
}

#[test]
fn line_fits_width() {
    let theme = crate::theme::ThemeManager::new(None, crate::theme::Mode::Dark, None).current;
    let st = Status {
        phase: Phase::Waiting("Claude Sonnet 4.5".into()),
        started: Some(0),
        tokens: Some((1234.0, false)),
    };
    let o = |width: usize, armed: bool| LineOpts {
        theme: &theme,
        spinner: "⠋",
        spinner_color: theme.text.base,
        interrupt_key: "esc",
        armed,
        now: 65_000,
        width,
    };
    assert_eq!(
        text(&line(&st, &o(100, false))),
        "⠋ Waiting for Claude Sonnet 4.5… (1m 05s · ↓ 1.2k tokens · esc to interrupt)"
    );
    assert_eq!(
        text(&line(&st, &o(100, true))),
        "⠋ Waiting for Claude Sonnet 4.5… (1m 05s · ↓ 1.2k tokens · esc again to interrupt)"
    );
    assert_eq!(
        text(&line(&st, &o(60, false))),
        "⠋ Waiting for Claude Sonnet 4.5… (1m 05s · esc to interrupt)"
    );
    assert_eq!(
        text(&line(&st, &o(41, false))),
        "⠋ Waiting for Claude Sonnet 4.5… (1m 05s)"
    );
    assert_eq!(
        text(&line(&st, &o(40, false))),
        "⠋ Waiting for Claude Sonnet 4.… (1m 05s)"
    );
    assert_eq!(
        text(&line(&st, &o(30, false))),
        "⠋ Waiting for Claude… (1m 05s)"
    );
    assert_eq!(text(&line(&st, &o(12, false))), "⠋ Waiting f…");
    for w in 0..120 {
        assert!(line(&st, &o(w, false)).width() <= w, "width {w}");
    }
}
