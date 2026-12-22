use super::*;

/// A session with no model of its own resumes on the model its newest assistant message ran on, which is what
/// keeps a conversation from moving to a newer server default mid-way (`runner/model.ts` `store.lastModel`).
#[test]
fn last_model_follows_the_newest_assistant_message() {
    let db = oc_storage::Database::memory().unwrap();
    db.with(|c| {
        c.execute_batch(
            "INSERT INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('global', '/', 0, 0, '[]');
             INSERT INTO session_v2 (id, project_id, slug, directory, version, time_created, time_updated)
               VALUES ('ses_m', 'global', 's', '/tmp', 'v', 1, 1);"
        )
    })
    .unwrap();
    let assistant = |id: &str, seq: i64, model: &str| {
        db.with(|c| {
            c.execute(
                "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) \
                 VALUES (?, 'ses_m', 'assistant', ?, 0, 0, ?)",
                rusqlite::params![id, seq, model],
            )
        })
        .unwrap()
    };
    // A user row and a message with no model neither provide nor shadow the answer.
    db.with(|c| {
        c.execute(
            "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) \
             VALUES ('msg_user', 'ses_m', 'user', 1, 0, 0, '{}')",
            [],
        )
    })
    .unwrap();
    assert_eq!(db.with(|c| Sessions::last_model(c, "ses_m")).unwrap(), None);
    assistant(
        "msg_a",
        2,
        r#"{"model":{"id":"sonnet","providerID":"anthropic"}}"#,
    );
    assert_eq!(
        db.with(|c| Sessions::last_model(c, "ses_m")).unwrap(),
        Some(ModelRef {
            id: "sonnet".into(),
            provider_id: "anthropic".into(),
            variant: None,
        })
    );
    // The newest assistant message wins, variant included.
    assistant(
        "msg_b",
        3,
        r#"{"model":{"id":"opus","providerID":"anthropic","variant":"high"}}"#,
    );
    assert_eq!(
        db.with(|c| Sessions::last_model(c, "ses_m"))
            .unwrap()
            .map(|m| (m.id, m.variant)),
        Some(("opus".to_string(), Some("high".to_string())))
    );
    // A row with no recorded model falls through rather than shadowing the one before it.
    assistant("msg_c", 4, "{}");
    assert_eq!(
        db.with(|c| Sessions::last_model(c, "ses_m"))
            .unwrap()
            .map(|m| m.id),
        None
    );
}

#[test]
fn physical_directory_resolves_roots_and_nested_directories() {
    let dir = tempfile::tempdir().unwrap();
    let root = oc_util::fs::canonicalize(dir.path()).unwrap();
    let nested = root.join("sub");
    std::fs::create_dir(&nested).unwrap();
    let expected_root = crate::location::canonical_directory(&root.display().to_string());
    let expected_nested = crate::location::canonical_directory(&nested.display().to_string());
    assert_eq!(
        physical_directory(&root.join("sub/..").display().to_string()),
        expected_root
    );
    assert_eq!(
        physical_directory(&format!("{}/sub/", root.display())),
        expected_nested
    );
    assert_eq!(relative(&root, &root), "");
    assert_eq!(relative(&root, &nested), "sub");
}

#[cfg(unix)]
#[test]
fn physical_directory_resolves_symlinks_but_keeps_a_missing_path_lexical() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let real = root.join("proj");
    let link = root.join("link");
    std::fs::create_dir(&real).unwrap();
    symlink(&real, &link).unwrap();
    assert_eq!(
        physical_directory(&link.display().to_string()),
        real.display().to_string()
    );
    let missing = root.join("missing/../also-missing");
    assert_eq!(
        physical_directory(&missing.display().to_string()),
        root.join("also-missing").display().to_string()
    );
}
