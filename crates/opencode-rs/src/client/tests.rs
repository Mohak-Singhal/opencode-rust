use super::*;

#[test]
fn ops_loaded() {
    let op = OPS.get("session.list").unwrap();
    assert_eq!(op.method, "GET");
    assert_eq!(op.path, "/api/session");
    assert_eq!(OPS.get("session.remove").unwrap().success, 204);
}

#[test]
fn query_encoding() {
    let mut q = vec![];
    append_query(
        &mut q,
        "location",
        &serde_json::json!({"directory": "/a b"}),
    );
    append_query(&mut q, "parentID", &Value::Null);
    assert_eq!(
        q,
        vec![
            ("location[directory]".to_string(), "/a b".to_string()),
            ("parentID".into(), "null".into())
        ]
    );
    assert_eq!(encode_component("ses/a b"), "ses%2Fa%20b");
}
