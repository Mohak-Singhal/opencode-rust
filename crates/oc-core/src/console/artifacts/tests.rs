use super::*;

#[test]
fn slugs_follow_consoles_rules() {
    assert_eq!(slugify("Q3 Report!"), Some("q3-report".into()));
    assert_eq!(slugify("  --Hello__World--  "), Some("hello-world".into()));
    assert_eq!(slugify("!!!"), None);
    assert_eq!(
        new_slug("Q3 Report!", "art_01HZY7ABCDEF"),
        "q3-report-abcdef"
    );
    assert_eq!(new_slug("???", "art_x1"), "artifact-art_x1");
    let long = "a".repeat(46) + "-b";
    assert_eq!(
        new_slug(&long, "art_123456"),
        format!("{}-123456", "a".repeat(46))
    );
}

#[test]
fn artifact_console_prompt_names_index_md() {
    assert!(prompt(false).contains("index.html or index.md at its root."));
    assert!(prompt(true).contains("index.html or index.md at its root."));
    assert!(prompt(true).ends_with("Comments wake this session."));
}

#[test]
fn artifact_console_workspace_derivation() {
    let meta = |pairs: &[(&str, &str)]| {
        let mut m = serde_json::Map::new();
        for (k, v) in pairs {
            m.insert(k.to_string(), json!(v));
        }
        Some(m)
    };
    let oauth = CredentialValue::Oauth {
        method_id: "device".into(),
        refresh: "r".into(),
        access: "a".into(),
        expires: 0,
        metadata: meta(&[("orgID", "org_1")]),
    };
    assert_eq!(workspace_of(&oauth).unwrap(), "console:org_1");
    let oauth = CredentialValue::Oauth {
        method_id: "device".into(),
        refresh: "r".into(),
        access: "a".into(),
        expires: 0,
        metadata: meta(&[("accountID", "acct_9")]),
    };
    assert_eq!(workspace_of(&oauth).unwrap(), "console:account-acct_9");
    let key = CredentialValue::Key {
        key: "secret-key".into(),
        metadata: None,
    };
    assert_eq!(
        workspace_of(&key).unwrap(),
        format!("console:key-{}", &sha256(b"secret-key")[..12])
    );
    let key = CredentialValue::Key {
        key: "k".into(),
        metadata: meta(&[
            ("orgID", "org_2"),
            ("server", "https://console.example.test"),
        ]),
    };
    assert_eq!(
        workspace_of(&key).unwrap(),
        "console:console.example.test:org_2"
    );
    let external = CredentialValue::External {
        method_id: "x".into(),
        metadata: None,
    };
    assert_eq!(
        workspace_of(&external).unwrap_err(),
        "OpenCode Console is not connected"
    );
    let nameless = CredentialValue::Oauth {
        method_id: "device".into(),
        refresh: "r".into(),
        access: "a".into(),
        expires: 0,
        metadata: None,
    };
    assert_eq!(
        workspace_of(&nameless).unwrap_err(),
        "OpenCode Console's sign-in names no workspace"
    );
}
