use super::*;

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
