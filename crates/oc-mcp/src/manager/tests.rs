use super::*;

#[test]
fn events_are_declared_by_default() {
    assert!(ManagerOptions::default().mcp_events);
}

/// `reconcile` (core/src/mcp/index.ts): the first reconcile announces disabled servers, then forks each
/// startup, whose `pending` announcement lands before the State notification returns.
#[tokio::test]
async fn startup_statuses_are_published_before_set_servers_returns() {
    let manager = McpManager::new(ManagerOptions {
        directory: std::env::temp_dir(),
        client_info: ClientInfo {
            name: "opencode".into(),
            version: "test".into(),
        },
        credentials: None,
        elicitation: None,
        pool: None,
        mcp_events: false,
        mcp_skills: false,
        identity_tokens: None,
    });
    let seen: Arc<Mutex<Vec<McpEvent>>> = Arc::default();
    let sink_seen = seen.clone();
    manager.on_event(Arc::new(move |event: &McpEvent| {
        sink_seen.lock().push(event.clone())
    }));
    let servers: IndexMap<String, ServerConfig> = serde_json::from_value(serde_json::json!({
        "a": {"type": "local", "command": ["/nonexistent/opencode-rs-mcp-test"]},
        "off": {"type": "local", "command": ["/nonexistent/opencode-rs-mcp-test"], "disabled": true},
        "b": {"type": "local", "command": ["/nonexistent/opencode-rs-mcp-test"]},
    }))
    .unwrap();
    manager.set_servers(servers).await;
    let seen = seen.lock().clone();
    let status = |server: &str| McpEvent::StatusChanged {
        server: server.into(),
    };
    assert_eq!(
        seen[..3],
        [status("off"), status("a"), status("b")],
        "{seen:?}"
    );
    let statuses: Vec<(String, Status)> = manager
        .servers()
        .into_iter()
        .map(|s| (s.name, s.status))
        .collect();
    assert!(
        statuses.contains(&("off".into(), Status::Disabled)),
        "{statuses:?}"
    );
}

#[test]
fn unavailable_messages() {
    assert_eq!(
        unavailable_message("s", &Status::failed("boom")),
        "MCP server \"s\" is not connected: boom. Reconnect it from /mcps."
    );
    assert_eq!(
        unavailable_message("s", &Status::needs_auth("x")),
        "MCP server \"s\" needs authentication: x. Sign in from /mcps."
    );
    assert_eq!(
        unavailable_message("s", &Status::Disabled),
        "MCP server \"s\" is disabled."
    );
    assert_eq!(
        unavailable_message("s", &Status::Pending),
        "MCP server \"s\" is not connected."
    );
    assert_eq!(
        ManagerError::NotFound("x".into()).to_string(),
        "MCP server not found: x"
    );
}

#[test]
fn locale_ordering() {
    let mut names = vec!["b", "A", "a", "C"];
    names.sort_by(|a, b| locale_cmp(a, b));
    assert_eq!(names, vec!["a", "A", "b", "C"]);
}
