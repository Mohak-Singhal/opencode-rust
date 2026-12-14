//! Tests for store event projection, inbox, permissions, forms, sessions, and jobs.

use super::*;

fn ev(kind: &str, data: Value) -> Event {
    Event {
        id: format!("evt_{}", crate::util::id_body(false)),
        created: 1000,
        kind: kind.into(),
        data,
        ..Default::default()
    }
}

#[test]
fn borrowed_payload_decoding_preserves_lenient_wire_types() {
    let data = json!({"id": "job", "sessionID": "ses_1", "unknown": {"large": [1,2,3]}, "action": "read", "resources": ["file"]});
    let before = data.clone();
    let old: PermissionRequest = serde_json::from_value(data.clone()).unwrap();
    assert_eq!(decode_event::<PermissionRequest>(&data).unwrap(), old);
    assert_eq!(data, before);
    assert!(decode_event::<PermissionRequest>(&Value::Null).is_err());
}

#[test]
fn routed_events_advance_generation_once_and_unknown_events_still_invalidate_catalogs() {
    let mut store = Store::new("/tmp");
    store.mark_requested("/tmp", Catalog::Models);
    let kinds = [
        "session.inbox.unknown",
        "session.step.unknown",
        "session.text.unknown",
        "session.tool.unknown",
        "permission.unknown",
        "form.unknown",
    ];
    for (i, kind) in kinds.into_iter().enumerate() {
        assert!(
            store
                .apply(&ev(kind, json!({"sessionID":"ses_1"})))
                .is_empty()
        );
        assert_eq!(store.generation, i as u64 + 1);
    }
    let fx = store.apply(&Event {
        location: Some(LocationRef {
            directory: "/tmp".into(),
            workspace_id: None,
        }),
        ..ev("model.updated", json!({}))
    });
    assert_eq!(fx, vec![Effect::Catalog("/tmp".into(), Catalog::Models)]);
    assert_eq!(store.generation, 7);
}

#[test]
fn streaming_assistant() {
    let mut s = Store::new("/tmp");
    s.apply(&ev("session.step.started", json!({"sessionID":"ses_1","assistantMessageID":"msg_a","agent":"build","model":{"id":"m","providerID":"p"},"started":5})));
    // 2.3.0: the first output token is recorded on the message, and cleared when the step restarts.
    s.apply(&Event {
        created: 1500,
        ..ev(
            "session.step.first-token",
            json!({"sessionID":"ses_1","assistantMessageID":"msg_a"}),
        )
    });
    assert_eq!(s.messages("ses_1")[0].time.first_token, Some(1500));
    s.apply(&ev("session.step.started", json!({"sessionID":"ses_1","assistantMessageID":"msg_a","agent":"build","model":{"id":"m","providerID":"p"},"started":5})));
    assert_eq!(s.messages("ses_1")[0].time.first_token, None);
    s.apply(&ev(
        "session.text.started",
        json!({"sessionID":"ses_1","assistantMessageID":"msg_a","ordinal":0}),
    ));
    s.apply(&ev(
        "session.text.delta",
        json!({"sessionID":"ses_1","assistantMessageID":"msg_a","ordinal":0,"delta":"Hel"}),
    ));
    s.apply(&ev(
        "session.text.delta",
        json!({"sessionID":"ses_1","assistantMessageID":"msg_a","ordinal":0,"delta":"lo"}),
    ));
    let m = &s.messages("ses_1")[0];
    assert!(matches!(&m.content[0], Content::Text { text, .. } if text == "Hello"));
    s.apply(&ev(
        "session.tool.input.started",
        json!({"sessionID":"ses_1","assistantMessageID":"msg_a","id":"t1","name":"read"}),
    ));
    s.apply(&ev(
        "session.tool.input.delta",
        json!({"sessionID":"ses_1","assistantMessageID":"msg_a","id":"t1","delta":"{\"pa"}),
    ));
    s.apply(&ev("session.tool.called", json!({"sessionID":"ses_1","assistantMessageID":"msg_a","id":"t1","input":{"path":"a.ts"},"executed":true})));
    s.apply(&ev("session.tool.success", json!({"sessionID":"ses_1","assistantMessageID":"msg_a","id":"t1","content":[{"type":"text","text":"x"}],"executed":true})));
    let m = &s.messages("ses_1")[0];
    let Content::Tool(t) = &m.content[1] else {
        panic!()
    };
    assert_eq!(t.state.status, "completed");
    assert_eq!(t.state.input["path"], "a.ts");
    s.apply(&ev("session.step.ended", json!({"sessionID":"ses_1","assistantMessageID":"msg_a","finish":"stop","cost":0.1,"tokens":{"input":1,"output":2,"reasoning":0,"cache":{"read":0,"write":0}}})));
    assert_eq!(s.messages("ses_1")[0].finish.as_deref(), Some("stop"));
    s.apply(&ev(
        "session.execution.started",
        json!({"sessionID":"ses_1"}),
    ));
    assert!(s.is_running("ses_1"));
    s.apply(&ev(
        "session.execution.succeeded",
        json!({"sessionID":"ses_1"}),
    ));
    assert!(!s.is_running("ses_1"));
    assert_eq!(s.messages("ses_1").last().unwrap().kind, "idle");
}

/// v2.1 events carry provider data as `native`; a provider compaction's window is `native.messages`.
#[test]
fn native_data_and_provider_compaction() {
    let mut s = Store::new("/tmp");
    s.apply(&ev("session.step.started", json!({"sessionID":"ses_1","assistantMessageID":"msg_a","agent":"build","model":{"id":"m","providerID":"p"},"started":5})));
    s.apply(&ev(
        "session.reasoning.started",
        json!({"sessionID":"ses_1","assistantMessageID":"msg_a","ordinal":0,"native":{"id":"r"}}),
    ));
    s.apply(&ev("session.reasoning.ended", json!({"sessionID":"ses_1","assistantMessageID":"msg_a","ordinal":0,"text":"t","native":{"sig":"s"}})));
    assert!(
        matches!(&s.messages("ses_1")[0].content[0], Content::Reasoning { native: Some(n), .. } if n == &json!({"sig":"s"}))
    );
    s.apply(&ev(
        "session.compaction.started",
        json!({"sessionID":"ses_1","reason":"manual"}),
    ));
    s.apply(&ev(
        "session.compaction.ended",
        json!({"sessionID":"ses_1","reason":"manual","text":"","native":{"messages":[]}}),
    ));
    let m = s
        .messages("ses_1")
        .iter()
        .rev()
        .find(|m| m.kind == "compaction")
        .unwrap();
    assert_eq!(m.status.as_deref(), Some("completed"));
    assert_eq!(m.native, Some(json!({"messages":[]})));
}

#[test]
fn inbox_flow() {
    let mut s = Store::new("/tmp");
    s.admit_prompt("ses_1", "msg_1", "hi", json!([]), "steer");
    assert_eq!(s.messages("ses_1").len(), 1);
    assert!(s.outbox.contains("msg_1"));
    s.apply(&ev("session.inbox.enqueued", json!({"sessionID":"ses_1","inboxID":"msg_1","item":{"type":"user","payload":{"text":"hi"},"delivery":"steer"}})));
    assert!(!s.outbox.contains("msg_1"));
    assert_eq!(s.pending_status("ses_1", "msg_1"), Some("starting"));
    s.apply(&ev(
        "session.inbox.delivered",
        json!({"sessionID":"ses_1","inboxID":"msg_1"}),
    ));
    assert!(s.pending["ses_1"].is_empty());
    assert_eq!(s.messages("ses_1").len(), 1);
    s.admit_prompt("ses_1", "msg_2", "again", json!([]), "queue");
    s.rollback_prompt("ses_1", "msg_2");
    assert_eq!(s.messages("ses_1").len(), 1);
}

#[test]
fn permissions_forms() {
    let mut s = Store::new("/tmp");
    s.apply(&ev(
        "permission.asked",
        json!({"id":"per_1","sessionID":"ses_1","action":"edit","resources":["a"]}),
    ));
    s.apply(&ev(
        "permission.asked",
        json!({"id":"per_1","sessionID":"ses_1","action":"edit","resources":["a"]}),
    ));
    assert_eq!(s.permissions_for("ses_1").len(), 1);
    s.apply(&ev(
        "permission.replied",
        json!({"requestID":"per_1","sessionID":"ses_1","reply":"once"}),
    ));
    assert!(s.permissions_for("ses_1").is_empty());
    let mut e = ev(
        "form.created",
        json!({"form":{"id":"frm_1","sessionID":"ses_1","title":"Q","fields":[{"key":"a","type":"boolean"}]}}),
    );
    e.location = Some(LocationRef {
        directory: "/tmp".into(),
        workspace_id: None,
    });
    s.apply(&e);
    assert_eq!(s.forms_for("ses_1").len(), 1);
    s.apply(&ev(
        "form.replied",
        json!({"id":"frm_1","sessionID":"ses_1","answer":{}}),
    ));
    assert!(s.forms_for("ses_1").is_empty());
}

#[test]
fn revert_commit_truncates() {
    let mut s = Store::new("/tmp");
    s.apply_messages(
        "ses_1",
        vec![
            Message {
                id: "msg_3".into(),
                kind: "user".into(),
                ..Default::default()
            },
            Message {
                id: "msg_2".into(),
                kind: "user".into(),
                ..Default::default()
            },
            Message {
                id: "msg_1".into(),
                kind: "user".into(),
                ..Default::default()
            },
        ],
        None,
    );
    assert_eq!(s.messages("ses_1")[0].id, "msg_1");
    s.apply(&ev(
        "session.revert.committed",
        json!({"sessionID":"ses_1","to":"msg_2"}),
    ));
    assert_eq!(s.messages("ses_1").len(), 1);
}

#[test]
fn family_index() {
    let mut s = Store::new("/tmp");
    s.remember(SessionInfo {
        id: "ses_c".into(),
        parent_id: Some("ses_p".into()),
        ..Default::default()
    });
    assert_eq!(s.family_of("ses_c"), vec!["ses_c".to_string()]);
    s.remember(SessionInfo {
        id: "ses_p".into(),
        ..Default::default()
    });
    let mut fam = s.family_of("ses_c");
    fam.sort();
    assert_eq!(fam, vec!["ses_c".to_string(), "ses_p".to_string()]);
    s.apply(&ev("session.deleted", json!({"sessionID":"ses_c"})));
    assert_eq!(s.family_of("ses_p"), vec!["ses_p".to_string()]);
}

/// #60459 (`data.ts` `markDeleted` / `clearDeleted`): deleted sessions are remembered, capped at 512.
#[test]
fn deleted_sessions_stay_evicted_until_created_again() {
    let mut s = Store::new("/tmp");
    s.remember(SessionInfo {
        id: "ses_a".into(),
        ..Default::default()
    });
    s.messages.insert(
        "ses_a".into(),
        vec![Message {
            id: "msg_1".into(),
            kind: "user".into(),
            ..Default::default()
        }],
    );
    let started = s.deletion_epoch;
    s.apply(&ev("session.deleted", json!({"sessionID":"ses_a"})));
    assert!(!s.sessions.contains_key("ses_a") && s.messages("ses_a").is_empty());
    assert!(s.is_missing("ses_a"));
    // A sync that started before the deletion drops its answer; one that started after keeps it.
    assert!(s.deleted_since("ses_a", started));
    assert!(!s.deleted_since("ses_a", s.deletion_epoch));
    // `session.created`, `remember` and a local create clear the mark.
    s.apply(&ev("session.created", json!({"sessionID":"ses_a"})));
    assert!(!s.is_missing("ses_a") && !s.deleted_since("ses_a", started));
    s.mark_deleted("ses_a");
    s.remember(SessionInfo {
        id: "ses_a".into(),
        ..Default::default()
    });
    assert!(!s.is_missing("ses_a"));
    s.mark_deleted("ses_a");
    s.admit_session(
        "ses_a",
        LocationRef {
            directory: "/tmp".into(),
            workspace_id: None,
        },
        None,
        None,
    );
    assert!(!s.is_missing("ses_a"));
    // A session still being created here is left alone.
    s.mark_deleted("ses_a");
    assert!(s.sessions.contains_key("ses_a") && !s.is_missing("ses_a"));
}

#[test]
fn deleted_sessions_are_capped_oldest_first() {
    let mut s = Store::new("/tmp");
    for i in 0..DELETED_SESSION_LIMIT + 3 {
        s.mark_deleted(&format!("ses_{i}"));
    }
    // Re-marking moves a session to the newest end.
    s.mark_deleted("ses_3");
    s.mark_deleted("ses_x");
    assert_eq!(s.missing.len(), DELETED_SESSION_LIMIT);
    for gone in ["ses_0", "ses_1", "ses_2", "ses_4"] {
        assert!(!s.is_missing(gone), "{gone}");
    }
    assert!(s.is_missing("ses_3") && s.is_missing("ses_5") && s.is_missing("ses_x"));
}

// ---- `solid-job.test.ts` (2.4.1, #64956) ------------------------------------------------------------------------

fn job(id: &str, status: &str, session: &str) -> JobInfo {
    JobInfo {
        id: id.into(),
        kind: "codemode".into(),
        session_id: session.into(),
        status: status.into(),
        ..Default::default()
    }
}

fn job_update(s: &mut Store, info: &JobInfo) -> Vec<Effect> {
    s.apply(&ev(
        "experimental.job.updated",
        json!({ "info": serde_json::to_value(info).unwrap() }),
    ))
}

fn job_ids(s: &Store) -> Vec<String> {
    s.jobs_for("ses_root")
        .into_iter()
        .map(|j| j.id.clone())
        .collect()
}

#[test]
fn lists_a_trees_running_jobs_and_follows_job_events() {
    let mut s = Store::new("/project");
    job_update(&mut s, &job("job_stale", "running", "ses_root"));
    assert!(s.job_sync_start("ses_root"));
    // A second sync joins the one in flight.
    assert!(!s.job_sync_start("ses_root"));
    assert!(!s.apply_job_list(
        "ses_root",
        Some(vec![
            job("job_listed", "running", "ses_root"),
            job("job_grandchild", "running", "ses_grandchild")
        ])
    ));
    // The grandchild's session isn't loaded: the server listed it for the tree.
    assert_eq!(job_ids(&s), ["job_listed", "job_grandchild"]);
    assert!(!s.job_sync_start("ses_root"));

    job_update(&mut s, &job("job_live", "running", "ses_root"));
    assert_eq!(job_ids(&s), ["job_listed", "job_grandchild", "job_live"]);
    job_update(
        &mut s,
        &job("job_grandchild", "completed", "ses_grandchild"),
    );
    job_update(&mut s, &job("job_listed", "cancelled", "ses_root"));
    assert_eq!(job_ids(&s), ["job_live"]);
}

#[test]
fn applies_job_events_that_arrive_while_the_list_is_in_flight() {
    let mut s = Store::new("/project");
    assert!(s.job_sync_start("ses_root"));
    job_update(&mut s, &job("job_started", "running", "ses_root"));
    job_update(&mut s, &job("job_settled", "completed", "ses_root"));
    s.apply_job_list(
        "ses_root",
        Some(vec![job("job_settled", "running", "ses_root")]),
    );
    assert_eq!(job_ids(&s), ["job_started"]);
}

#[test]
fn re_lists_on_reconnect_and_forgets_a_deleted_tree() {
    let mut s = Store::new("/project");
    assert!(s.job_sync_start("ses_root"));
    s.apply_job_list(
        "ses_root",
        Some(vec![
            job("job_a", "running", "ses_root"),
            job("job_b", "running", "ses_root"),
        ]),
    );
    assert_eq!(job_ids(&s), ["job_a", "job_b"]);

    let fx = s.apply(&ev("server.connected", json!({})));
    assert!(fx.contains(&Effect::JobSync("ses_root".into())));
    // The reconnect's list is in flight, so another sync joins it.
    assert!(!s.job_sync_start("ses_root"));
    assert!(!s.apply_job_list("ses_root", Some(vec![job("job_b", "running", "ses_root")])));
    assert_eq!(job_ids(&s), ["job_b"]);

    s.apply(&ev("session.deleted", json!({ "sessionID": "ses_root" })));
    assert!(job_ids(&s).is_empty());
    let fx = s.apply(&ev("server.connected", json!({})));
    assert!(!fx.iter().any(|e| matches!(e, Effect::JobSync(_))));
}

#[test]
fn a_tree_invalidated_while_listing_lists_again_and_a_failed_list_changes_nothing() {
    let mut s = Store::new("/project");
    assert!(s.job_sync_start("ses_root"));
    s.apply_job_list("ses_root", Some(vec![job("job_a", "running", "ses_root")]));
    s.job_invalidate("ses_root");
    assert!(s.job_sync_start("ses_root"));
    // A reconnect lands while the list is in flight: once it settles, the tree lists again.
    s.job_invalidate("ses_root");
    assert!(s.apply_job_list("ses_root", Some(vec![])));
    assert!(job_ids(&s).is_empty());
    assert!(s.job_sync_start("ses_root"));
    assert!(!s.apply_job_list("ses_root", None));
    // A failed list can be tried again.
    assert!(s.job_sync_start("ses_root"));
    // A tree deleted while its list is in flight drops the answer.
    s.mark_deleted("ses_root");
    assert!(!s.apply_job_list(
        "ses_root",
        Some(vec![job("job_late", "running", "ses_root")])
    ));
    assert!(s.jobs.is_empty() && s.job_tree.is_empty());
}

#[test]
fn job_events_place_jobs_by_loaded_parents_and_subagent_children() {
    let mut s = Store::new("/project");
    s.remember(SessionInfo {
        id: "ses_root".into(),
        ..Default::default()
    });
    s.remember(SessionInfo {
        id: "ses_child".into(),
        parent_id: Some("ses_root".into()),
        ..Default::default()
    });
    assert!(s.job_sync_start("ses_root"));
    s.apply_job_list("ses_root", Some(vec![]));
    job_update(&mut s, &job("job_child", "running", "ses_child"));
    job_update(&mut s, &job("job_other", "running", "ses_other"));
    let sub = JobInfo {
        kind: "subagent".into(),
        child_session_id: Some("ses_child".into()),
        ..job("job_sub", "running", "ses_elsewhere")
    };
    job_update(&mut s, &sub);
    assert_eq!(job_ids(&s), ["job_child", "job_sub"]);
    assert!(
        s.job_tree["ses_root"].contains("job_child")
            && !s.job_tree["ses_root"].contains("job_other")
    );
    assert_eq!(s.jobs_for("ses_other").len(), 1);
}
