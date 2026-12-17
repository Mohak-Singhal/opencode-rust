use super::*;

#[test]
fn set_list_resolve_remove_roundtrip() {
    let db = Database::memory().unwrap();
    let (summary, previous) = set(&db, "MY_KEY", "hunter2-value", "global", None).unwrap();
    assert_eq!(summary.name, "MY_KEY");
    assert_eq!(summary.scope, "global");
    assert!(previous.is_none());
    let listed = list(&db, None, None).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, summary.id);
    // Rotation reports the previous value and keeps id/time_created.
    let (rotated, previous) = set(&db, "MY_KEY", "rotated-value", "global", None).unwrap();
    assert_eq!(previous.as_deref(), Some("hunter2-value"));
    assert_eq!(rotated.id, summary.id);
    assert_eq!(rotated.time_created, summary.time_created);
    let resolved = resolve(&db, "prj_x").unwrap();
    assert_eq!(resolved["MY_KEY"], "rotated-value");
    let removed = remove(&db, "MY_KEY", "global", None).unwrap();
    assert_eq!(removed.unwrap().2, "rotated-value");
    assert!(list(&db, None, None).unwrap().is_empty());
}

#[test]
fn validation_rejects_reserved_and_bad_scope() {
    let db = Database::memory().unwrap();
    let err = set(&db, "PATH", "x", "global", None).unwrap_err();
    assert_eq!(err.field.as_deref(), Some("name"));
    let err = set(&db, "OK_NAME", "x", "project", None).unwrap_err();
    assert_eq!(err.field.as_deref(), Some("projectID"));
    let err = set(&db, "OK_NAME", "x", "global", Some("prj_1")).unwrap_err();
    assert_eq!(err.field.as_deref(), Some("projectID"));
    let err = set(&db, "OK_NAME", "", "global", None).unwrap_err();
    assert_eq!(err.field.as_deref(), Some("value"));
}

#[test]
fn redactor_scrubs_raw_and_encoded_variants() {
    let mut active = BTreeMap::new();
    active.insert("MY_KEY".to_string(), "s3cr3t-value".to_string());
    let redactor = Redactor::create(&active, &[]);
    assert!(redactor.active());
    assert_eq!(
        redactor.text("leaked s3cr3t-value here"),
        "leaked [REDACTED:MY_KEY] here"
    );
    let b64 = "czNjcjN0LXZhbHVl";
    assert_eq!(
        redactor.text(&format!("encoded {b64} done")),
        "encoded [REDACTED:MY_KEY] done"
    );
    // Short inputs pass through untouched.
    assert_eq!(redactor.text("tiny"), "tiny");
    // Window redaction across a chunk boundary.
    let scrubbed = redactor.window("prefix s3cr3t-", "value suffix", "", true);
    assert_eq!(scrubbed, "[REDACTED:MY_KEY] suffix");
}
