//! Unit tests for `pool`.

use super::*;
use serde_json::{Value, json};

fn remote(value: Value) -> ServerConfig {
    serde_json::from_value(value).unwrap()
}

/// `keys connections on everything that changes them, and on no secret or name` (mcp.test.ts).
#[test]
fn keys_connections_on_everything_that_changes_them_and_on_no_secret_or_name() {
    let base = remote(
        json!({"type": "remote", "url": "https://mcp.example.com", "headers": {"authorization": "secret"}}),
    );
    let local =
        remote(json!({"type": "local", "command": ["server"], "environment": {"TOKEN": "secret"}}));
    let key_of = |config: &ServerConfig, credential: Option<&str>| {
        key(&KeyInput {
            config,
            cwd: None,
            credential,
            client_info: None,
            mcp_events: false,
            mcp_skills: false,
        })
    };
    let local_key = |config: &ServerConfig, cwd: &str, client: Option<&ClientInfo>| {
        key(&KeyInput {
            config,
            cwd: Some(std::path::Path::new(cwd)),
            credential: None,
            client_info: client,
            mcp_events: false,
            mcp_skills: false,
        })
    };
    assert!(!key_of(&base, None).contains("secret"));
    assert!(!local_key(&local, "/a", None).contains("secret"));
    assert_ne!(key_of(&base, Some("cred_a")), key_of(&base, Some("cred_b")));
    let other = remote(
        json!({"type": "remote", "url": "https://mcp.example.com", "headers": {"authorization": "other"}}),
    );
    assert_ne!(key_of(&other, None), key_of(&base, None));
    let raw = remote(
        json!({"type": "remote", "url": "https://mcp.example.com", "headers": {"authorization": "secret"}, "codemode": false}),
    );
    assert_ne!(key_of(&raw, None), key_of(&base, None));
    let enabled = remote(
        json!({"type": "remote", "url": "https://mcp.example.com", "headers": {"authorization": "secret"}, "disabled": false}),
    );
    assert_eq!(key_of(&enabled, None), key_of(&base, None));
    assert_ne!(local_key(&local, "/a", None), local_key(&local, "/b", None));
    let env =
        remote(json!({"type": "local", "command": ["server"], "environment": {"TOKEN": "other"}}));
    assert_ne!(local_key(&env, "/a", None), local_key(&local, "/a", None));
    let client = ClientInfo {
        name: "other".into(),
        version: "1".into(),
    };
    assert_ne!(
        local_key(&local, "/a", Some(&client)),
        local_key(&local, "/a", None)
    );
    let events = key(&KeyInput {
        config: &local,
        cwd: Some(std::path::Path::new("/a")),
        credential: None,
        client_info: None,
        mcp_events: true,
        mcp_skills: false,
    });
    assert_ne!(events, local_key(&local, "/a", None));
}

#[test]
fn pooling_offers_the_modern_revision() {
    let unset = remote(json!({"type": "remote", "url": "https://x", "pool": true}));
    assert!(pooled(&unset));
    assert_eq!(effective_config(&unset).protocol(), Some(Protocol::Auto));
    let legacy =
        remote(json!({"type": "remote", "url": "https://x", "pool": true, "protocol": "legacy"}));
    assert!(!pooled(&legacy));
    let pinned = remote(
        json!({"type": "remote", "url": "https://x", "pool": true, "protocol": "2026-07-28"}),
    );
    assert_eq!(
        effective_config(&pinned).protocol(),
        Some(Protocol::V2026_07_28)
    );
    // 2.5.1: remote servers pool by default (`pool !== false`).
    let plain = remote(json!({"type": "remote", "url": "https://x"}));
    assert!(pooled(&plain));
    assert_eq!(effective_config(&plain).protocol(), Some(Protocol::Auto));
    let off = remote(json!({"type": "remote", "url": "https://x", "pool": false}));
    assert!(!pooled(&off));
    assert_eq!(effective_config(&off).protocol(), None);
    let legacy_unset = remote(json!({"type": "remote", "url": "https://x", "protocol": "legacy"}));
    assert!(!pooled(&legacy_unset));
}
