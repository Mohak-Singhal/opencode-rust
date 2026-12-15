use super::*;
#[test]
fn source_and_triggers_from_the_pinned_v2_4_2_projection() {
    assert!(SOURCE.contains("CREATE VIEW session_search_source AS"));
    assert!(!SOURCE.contains("porter")); // tokenizer belongs to the FTS table, not projection
    assert!(INIT.contains("porter unicode61 remove_diacritics 2"));
    assert_eq!(
        TRIGGERS.matches("CREATE TRIGGER session_search_").count(),
        9
    );
    assert_eq!(fold("hóa đơn đ Ł œ"), "hóa dơn d L oe");
}
/// Session creation and messages use the actual v2.4.2-migrated in-memory database,
/// rather than a loose SQL stub, so the FTS triggers and paging operate on production schema.
#[test]
fn live_sqlite_index_and_history_cursor_without_network() {
    use oc_schema::event::SessionEvent;
    use oc_schema::types::LocationRef;
    use oc_storage::projector::Committing;
    let db = Database::memory().unwrap();
    db.with(|c| c.execute(
        "INSERT INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('fts_project', '/', 0, 0, '[]')",
        []
    )).unwrap();
    let event = SessionEvent::Created {
        session_id: "ses_fts_test".into(),
        project_id: "fts_project".into(),
        location: LocationRef {
            directory: "/test/search".into(),
            workspace_id: None,
        },
        subpath: None,
        parent_id: None,
        slug: "fts".into(),
        title: Some("Catalyst research".into()),
        agent: None,
        model: None,
        metadata: None,
        permissions: None,
        version: "test".into(),
    };
    db.commit_session_event(Committing {
        id: "evt_fts1",
        created: 1000,
        metadata: None,
        event: &event,
        media: false,
        part_rows: false,
    })
    .unwrap();
    for (idx, text) in [
        (1, "Hóa đơn report"),
        (2, "Initial task"),
        (3, "Third passage"),
        (4, "Fourth passage"),
        (5, "Fifth passage"),
    ] {
        db.with(|c| c.execute(
            "INSERT INTO session_message (id,session_id,type,seq,time_created,time_updated,data) VALUES (?,?, 'user',?,?,?,?)",
            rusqlite::params![format!("msg_fts{idx}"),"ses_fts_test",idx,1000+idx,1000+idx,json!({"time":{"created":1000+idx},"text":text}).to_string()]
        )).unwrap();
    }
    let listed = search(&db, &json!({}), "fts_project").unwrap();
    assert_eq!(listed["sessions"][0]["sessionID"], "ses_fts_test");
    let by_title = search(&db, &json!({"query":"catalyst"}), "fts_project").unwrap();
    assert_eq!(by_title["results"][0]["matches"][0]["type"], "title");
    let accented = search(&db, &json!({"query":"Hoa"}), "fts_project").unwrap();
    assert_eq!(
        accented["results"][0]["matches"][0]["messageID"],
        "msg_fts1"
    );
    let first = read(
        &db,
        &json!({"sessionID":"ses_fts_test","direction":"after","limit":2}),
    )
    .unwrap();
    assert_eq!(first["messages"].as_array().unwrap().len(), 2);
    assert_eq!(first["messages"][0]["messageID"], "msg_fts1");
    let cursor = first["newer"].as_str().unwrap();
    let second = read(
        &db,
        &json!({"sessionID":"ses_fts_test","direction":"after","limit":2,"messageID":cursor}),
    )
    .unwrap();
    assert_eq!(second["messages"][0]["messageID"], "msg_fts3");
    assert!(
        read(
            &db,
            &json!({"sessionID":"ses_fts_test","messageID":"msg_missing"})
        )
        .is_err()
    );
    assert!(read(&db, &json!({"sessionID":"ses_missing"})).is_err());
    db.with(|c| {
        c.execute(
            "UPDATE session_v2 SET title='Newspaper' WHERE id='ses_fts_test'",
            [],
        )
    })
    .unwrap();
    assert_eq!(
        search(&db, &json!({"query":"newspaper"}), "fts_project").unwrap()["results"][0]["matches"]
            [0]["type"],
        "title"
    );
    db.with(|c| c.execute("DELETE FROM session_message WHERE id='msg_fts1'", []))
        .unwrap();
    assert_eq!(
        search(&db, &json!({"query":"Hoa"}), "fts_project").unwrap()["results"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn directory_and_query_helpers() {
    assert_eq!(normalize_dir("/root/"), "/root");
    assert_eq!(escape_like("a%b_c"), "a\\%b\\_c");
    assert_eq!(
        fallback_query("some name"),
        Some("\"some\" OR \"name\"".into())
    );
    assert!(fts_syntax("foo AND bar"));
}
