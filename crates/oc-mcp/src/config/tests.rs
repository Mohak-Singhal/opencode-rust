use super::*;
use serde_json::json;

#[test]
fn parses_and_serializes_in_schema_order() {
    assert_eq!(Protocol::default(), Protocol::Auto);
    let value = json!({
        "type": "remote",
        "url": "https://example.com/mcp",
        "oauth": false,
        "headers": {"a": "b"},
        "timeout": {"execution": 5, "startup": 1}
    });
    let config: ServerConfig = serde_json::from_value(value).unwrap();
    let out = serde_json::to_string(&config).unwrap();
    assert_eq!(
        out,
        r#"{"type":"remote","url":"https://example.com/mcp","headers":{"a":"b"},"oauth":false,"timeout":{"startup":1,"execution":5}}"#
    );
    let local: ServerConfig =
        serde_json::from_value(json!({"type":"local","command":["x","y"],"protocol":"2026-07-28"}))
            .unwrap();
    assert_eq!(
        serde_json::to_string(&local).unwrap(),
        r#"{"type":"local","command":["x","y"],"protocol":"2026-07-28"}"#
    );
    assert!(
        serde_json::from_value::<ServerConfig>(json!({"type":"remote","url":"x","oauth":true}))
            .is_err()
    );
    assert!(
        serde_json::from_value::<ServerConfig>(
            json!({"type":"local","command":[],"timeout":{"startup":0}})
        )
        .is_err()
    );
    assert!(
        serde_json::from_value::<ServerConfig>(
            json!({"type":"remote","url":"x","oauth":{"callback_port":70000}})
        )
        .is_err()
    );
}

#[test]
fn merge_applies_global_timeouts_and_replaces_whole_entries() {
    let a: McpSection = serde_json::from_value(json!({
        "timeout": {"startup": 1000, "catalog": 2000},
        "servers": {
            "x": {"type": "local", "command": ["a"], "environment": {"K": "V"}},
            "y": {"type": "remote", "url": "https://y", "timeout": {"catalog": 5}}
        }
    }))
    .unwrap();
    let b: McpSection = serde_json::from_value(json!({
        "timeout": {"catalog": 3000},
        "servers": {"x": {"type": "local", "command": ["b"]}}
    }))
    .unwrap();
    let merged = merge_documents([&a, &b]);
    let keys: Vec<_> = merged.keys().cloned().collect();
    assert_eq!(keys, vec!["x", "y"]);
    assert_eq!(
        serde_json::to_value(&merged["x"]).unwrap(),
        json!({"type":"local","command":["b"],"timeout":{"startup":1000,"catalog":3000}})
    );
    assert_eq!(
        serde_json::to_value(&merged["y"]).unwrap(),
        json!({"type":"remote","url":"https://y","timeout":{"startup":1000,"catalog":5}})
    );
    assert_eq!(
        merged["y"].execution_timeout_ms(),
        DEFAULT_EXECUTION_TIMEOUT_MS
    );
}

#[test]
fn codemode_defaults() {
    let mut servers: IndexMap<String, ServerConfig> = serde_json::from_value(json!({
        "exec": {"type": "local", "command": ["executor", "mcp", "--x"]},
        "execset": {"type": "local", "command": ["executor", "mcp"], "codemode": true},
        "remote": {"type": "remote", "url": "https://executor.sh/team/mcp/"},
        "ph": {"type": "remote", "url": "https://mcp-eu.posthog.com/mcp"},
        "ph2": {"type": "remote", "url": "https://mcp.posthog.com/mcp?mode=x"},
        "ph3": {"type": "remote", "url": "https://mcp.posthog.com/mcp", "headers": {"X-PostHog-MCP-Mode": "a"}}
    }))
    .unwrap();
    apply_codemode_defaults(&mut servers);
    assert_eq!(servers["exec"].codemode(), Some(false));
    assert_eq!(servers["execset"].codemode(), Some(true));
    assert_eq!(servers["remote"].codemode(), Some(false));
    assert_eq!(servers["ph"].codemode(), None);
    let headers = servers["ph"].as_remote().unwrap().headers.clone().unwrap();
    assert_eq!(
        headers.get("x-posthog-mcp-mode").map(String::as_str),
        Some("tools")
    );
    assert!(servers["ph2"].as_remote().unwrap().headers.is_none());
    assert_eq!(
        servers["ph3"]
            .as_remote()
            .unwrap()
            .headers
            .as_ref()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn migrates_v1() {
    let server = migrate_v1_server(&json!({
        "type": "remote", "url": "https://x", "enabled": false, "timeout": 9,
        "oauth": {"clientId": "id", "callbackPort": 1234, "redirectUri": "http://127.0.0.1:1234/cb"}
    }))
    .unwrap();
    assert_eq!(
        serde_json::to_value(&server).unwrap(),
        json!({"type":"remote","url":"https://x","oauth":{"client_id":"id","callback_port":1234,"redirect_uri":"http://127.0.0.1:1234/cb"},"disabled":true,"timeout":{"catalog":9,"execution":9}})
    );
    let local = migrate_v1_server(&json!({"type":"local","command":["a"],"enabled":true})).unwrap();
    assert_eq!(
        serde_json::to_value(&local).unwrap(),
        json!({"type":"local","command":["a"],"disabled":false})
    );
}
