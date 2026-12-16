//! Unit tests for the projector: message insertion with parts, revert summaries and rollback of a failed commit.

use super::*;

/// `insertMessage` (2.2.7): an assistant message inserted with content keeps an empty envelope and writes its
/// parts to `session_part` (ordinals from 0, created at the message's time, updated at the event's). No
/// event inserts one today (steps start empty), as upstream.
#[test]
fn inserts_an_assistant_message_with_content_as_part_rows() {
    let db = crate::Database::memory().unwrap();
    db.with(|c| {
            c.execute_batch(
                "INSERT INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('global', '/', 0, 0, '[]');
                 INSERT INTO session_v2 (id, project_id, slug, directory, version, time_created, time_updated) VALUES ('ses_x', 'global', 's', '/tmp', 'v', 1, 1);",
            )
        })
        .unwrap();
    let content = serde_json::json!([
        {"type": "text", "text": "hello"},
        {"type": "tool", "id": "call_1", "name": "read", "executed": true,
         "state": {"status": "completed", "input": {}, "content": [{"type": "text", "text": "ok"}]},
         "time": {"created": 3, "ran": 3, "completed": 4}}
    ]);
    let message: Message = serde_json::from_value(serde_json::json!({
        "id": "msg_a", "type": "assistant", "agent": "build",
        "model": {"id": "m", "providerID": "p", "variant": "default"},
        "content": content, "time": {"created": 3, "completed": 5}
    }))
    .unwrap();
    db.with(|c| insert_message_with(c, "ses_x", 7, &message, &[], false, 9))
        .unwrap();
    let data: String = db
        .with(|c| {
            c.query_row(
                "SELECT data FROM session_message WHERE id = 'msg_a'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    let data: Value = serde_json::from_str(&data).unwrap();
    assert_eq!(data["content"], serde_json::json!([]));
    #[allow(clippy::type_complexity)]
        let parts: Vec<(i64, String, Option<String>, i64, i64, String)> = db
            .with(|c| {
                let mut s = c.prepare(
                    "SELECT ordinal, type, call_id, time_created, time_updated, data FROM session_part WHERE message_id = 'msg_a' ORDER BY ordinal",
                )?;
                let rows = s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?;
                rows.collect()
            })
            .unwrap();
    assert_eq!(
        parts
            .iter()
            .map(|p| (p.0, p.1.as_str(), p.2.as_deref(), p.3, p.4))
            .collect::<Vec<_>>(),
        [(0, "text", None, 3, 9), (1, "tool", Some("call_1"), 3, 9)]
    );
    let mut rows = [(
        "msg_a".to_string(),
        "assistant".to_string(),
        data.to_string(),
    )];
    db.with(|c| crate::stored::with_parts(c, &mut rows))
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&rows[0].2).unwrap()["content"],
        content
    );
}

/// `terminalSummary`: a committed revert takes the terminal message at the boundary with it, so the session's
/// summary columns follow the newest one left instead of keeping the outcome the revert reverted away.
#[test]
fn a_committed_revert_moves_the_summary_to_the_newest_surviving_terminal() {
    let db = crate::Database::memory().unwrap();
    db.with(|c| {
            c.execute_batch(
                "INSERT INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('global', '/', 0, 0, '[]');
                 INSERT INTO session_v2 (id, project_id, slug, directory, version, time_created, time_updated, time_busy, time_idle, idle_outcome) VALUES ('ses_r', 'global', 's', '/tmp', 'v', 1, 1, 40, 40, 'succeeded');",
            )
        })
        .unwrap();
    // Two busy periods: the first succeeded at 10, the second failed at 40.
    for (seq, id, outcome, time) in [
        (1, "msg_idle_1", "succeeded", 10),
        (2, "msg_user", "", 20),
        (3, "msg_idle_2", "failed", 40),
    ] {
        if outcome.is_empty() {
            db.with(|c| {
                    c.execute(
                        "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES (?, 'ses_r', 'user', ?, ?, ?, ?)",
                        rusqlite::params![id, seq, time, time, serde_json::json!({"time":{"created":time},"text":"go"}).to_string()],
                    )
                })
                .unwrap();
            continue;
        }
        db.with(|c| {
                c.execute(
                    "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES (?, 'ses_r', 'idle', ?, ?, ?, ?)",
                    rusqlite::params![id, seq, time, time, serde_json::json!({"time":{"created":time},"outcome":outcome}).to_string()],
                )
            })
            .unwrap();
    }
    let event = oc_schema::event::SessionEvent::RevertCommitted {
        session_id: "ses_r".into(),
        to: "msg_idle_2".into(),
    };
    db.commit_session_event(Committing {
        id: "evt_r",
        created: 50,
        metadata: None,
        event: &event,
        media: false,
        part_rows: false,
    })
    .unwrap();
    let (outcome, idle, busy): (Option<String>, Option<i64>, Option<i64>) = db
        .with(|c| {
            c.query_row(
                "SELECT idle_outcome, time_idle, time_busy FROM session_v2 WHERE id = 'ses_r'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
        })
        .unwrap();
    assert_eq!(
        outcome.as_deref(),
        Some("succeeded"),
        "the failed terminal was reverted away"
    );
    assert_eq!(
        idle,
        Some(10),
        "the summary follows the newest surviving terminal"
    );
    // Not running, so a busy start after the newest terminal cannot survive: it is clamped to the terminal.
    assert_eq!(
        busy,
        Some(10),
        "a busy start whose messages no longer survive is clamped"
    );

    // A start after the newest terminal is an execution still running, which a revert commit can land during:
    // that busy time is not moved back to the surviving terminal.
    db.with(|c| {
        c.execute(
            "UPDATE session_v2 SET time_busy = 60 WHERE id = 'ses_r'",
            [],
        )
    })
    .unwrap();
    db.commit_session_event(Committing {
        id: "evt_r2",
        created: 70,
        metadata: None,
        event: &oc_schema::event::SessionEvent::RevertCommitted {
            session_id: "ses_r".into(),
            to: "msg_user".into(),
        },
        media: false,
        part_rows: false,
    })
    .unwrap();
    let (idle, busy): (Option<i64>, Option<i64>) = db
        .with(|c| {
            c.query_row(
                "SELECT time_idle, time_busy FROM session_v2 WHERE id = 'ses_r'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
        .unwrap();
    assert_eq!(idle, Some(10));
    assert_eq!(busy, Some(60), "a running execution keeps its busy time");
}

#[test]
fn failed_commit_hook_rolls_back_projection_and_sequence() {
    let db = crate::Database::memory().unwrap();
    db.with(|c| {
        c.execute_batch(
            "INSERT INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('global', '/', 0, 0, '[]');
             INSERT INTO session_v2 (id, project_id, slug, directory, version, time_created, time_updated) VALUES ('ses_atomic', 'global', 's', '/tmp', 'v', 1, 1);
             INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES ('msg_boundary', 'ses_atomic', 'user', 1, 1, 1, '{\"time\":{\"created\":1},\"text\":\"keep\"}');",
        )
    }).unwrap();
    let event = SessionEvent::RevertCommitted {
        session_id: "ses_atomic".into(),
        to: "msg_boundary".into(),
    };
    let result = db.commit_session_events(
        &[Committing {
            id: "evt_atomic",
            created: 10,
            metadata: None,
            event: &event,
            media: false,
            part_rows: false,
        }],
        |_, _, _| Err(anyhow::anyhow!("hook failed")),
    );
    assert_eq!(result.unwrap_err().to_string(), "hook failed");
    let (message_count, seq): (i64, i64) = db
        .with(|c| {
            let count = c.query_row(
                "SELECT count(*) FROM session_message WHERE id = 'msg_boundary'",
                [],
                |row| row.get(0),
            )?;
            Ok((count, latest_seq(c, "ses_atomic")?))
        })
        .unwrap();
    assert_eq!(message_count, 1, "the projection must be rolled back");
    assert_eq!(seq, -1, "a failed commit must not reserve a sequence");
}

#[test]
fn instruction_at_folds_notices_and_rewind_refolds() {
    let db = crate::Database::memory().unwrap();
    let notice = |id: &str, delta: Value| {
        serde_json::json!({
            "id": id, "type": "system", "text": "u",
            "metadata": {"notice": "instructions", "instructionDelta": delta}
        })
        .to_string()
    };
    db.with(|c| {
        c.execute_batch(
            "INSERT INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('global', '/', 0, 0, '[]');
             INSERT INTO session_v2 (id, project_id, slug, directory, version, time_created, time_updated) VALUES ('ses_x', 'global', 's', '/tmp', 'v', 1, 1);",
        )?;
        c.execute(
            "INSERT INTO instruction_state (session_id, epoch_start, through_seq, initial_values, current_values) VALUES (?, ?, ?, ?, ?)",
            rusqlite::params![
                "ses_x",
                10,
                30,
                r#"{"a":"h1"}"#,
                r#"{"a":"h1","b":"h2","c":"h3"}"#
            ],
        )?;
        for (id, seq, delta) in [
            ("n1", 20, serde_json::json!({"b": "h2"})),
            ("n2", 30, serde_json::json!({"c": "h3", "a": "removed"})),
        ] {
            c.execute(
                "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES (?, 'ses_x', 'system', ?, 1, 1, ?)",
                rusqlite::params![id, seq, notice(id, delta)],
            )?;
        }
        Ok::<(), rusqlite::Error>(())
    })
    .unwrap();
    db.with(|c| {
        let at10 = instruction_at(c, "ses_x", 10).unwrap().expect("at epoch");
        assert_eq!(at10.2, 10);
        assert_eq!(at10.3.get("a").and_then(|v| v.as_str()), Some("h1"));
        assert!(at10.3.get("b").is_none());
        let at25 = instruction_at(c, "ses_x", 25).unwrap().expect("at 25");
        assert_eq!(at25.2, 20);
        assert_eq!(at25.3.get("b").and_then(|v| v.as_str()), Some("h2"));
        assert!(instruction_at(c, "ses_x", 5).unwrap().is_none());
        instruction_rewind(c, "ses_x", 25).unwrap();
        let row: (i64, String) = c
            .query_row(
                "SELECT through_seq, current_values FROM instruction_state WHERE session_id = 'ses_x'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(row.0, 20);
        let current: Value = serde_json::from_str(&row.1).unwrap();
        assert_eq!(current["b"], "h2");
        assert_eq!(current["a"], "h1");
        instruction_rewind(c, "ses_x", 5).unwrap();
        let exists: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM instruction_state WHERE session_id = 'ses_x'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(exists, 0);
        Ok::<(), rusqlite::Error>(())
    })
    .unwrap();
}
