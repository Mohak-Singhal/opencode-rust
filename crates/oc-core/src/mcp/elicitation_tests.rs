use super::*;
use serde_json::json;

/// `register` in `mcp/index.ts`: remote servers become `mcp_<hash>` OAuth integrations (recorded
/// from upstream 2.1.4's `integration.list`), `oauth: false` and local servers don't, and
/// removed servers drop out.
#[tokio::test]
async fn remote_servers_register_oauth_integrations() {
    let integrations = oc_ai::credentials::integration::Integrations::new(
        oc_ai::credentials::store::MemoryCredentialStore::shared(),
    );
    let manager = Arc::new(McpManager::new(ManagerOptions {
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
    }));
    let servers = |v: serde_json::Value| {
        serde_json::from_value::<indexmap::IndexMap<String, oc_mcp::config::ServerConfig>>(v)
            .unwrap()
    };
    manager
        .set_servers(servers(json!({
            "alpha": {"type": "remote", "url": "http://127.0.0.1:9/alpha", "disabled": true},
            "plain": {"type": "remote", "url": "http://127.0.0.1:9/plain", "oauth": false, "disabled": true},
            "local": {"type": "local", "command": ["true"], "disabled": true},
        })))
        .await;
    register_integrations(&integrations, &manager);
    let list = integrations.list().await.unwrap();
    let mcp: Vec<serde_json::Value> = list
        .iter()
        .filter(|i| i.id.starts_with("mcp_"))
        .map(|i| serde_json::to_value(i).unwrap())
        .collect();
    assert_eq!(
        mcp,
        vec![
            json!({"id": "mcp_ad7fcff5e94db8a6", "name": "alpha", "metadata": {"source": "mcp"}, "methods": [{"id": "mcp_ad7fcff5e94db8a6", "type": "oauth", "label": "alpha"}], "connections": []})
        ]
    );
    let revision = integrations.revision();
    register_integrations(&integrations, &manager);
    assert_eq!(
        integrations.revision(),
        revision,
        "unchanged registrations are not re-published"
    );
    manager.set_servers(servers(json!({}))).await;
    register_integrations(&integrations, &manager);
    assert!(
        !integrations
            .list()
            .await
            .unwrap()
            .iter()
            .any(|i| i.id.starts_with("mcp_"))
    );
}

#[test]
fn machine_titles_fall_back() {
    let f = elicitation_field(
        "email",
        &json!({"type": "string", "title": "string with format email", "format": "email"}),
        true,
    );
    assert_eq!(
        f,
        json!({"key": "email", "title": "email", "required": true, "type": "string", "format": "email"})
    );
    let f = elicitation_field(
        "n",
        &json!({"type": "integer", "title": "Count", "description": "How many", "minimum": 1}),
        false,
    );
    assert_eq!(
        f,
        json!({"key": "n", "title": "Count", "description": "How many", "type": "integer", "minimum": 1})
    );
}

// mcp.test.ts: clients drop `form.created` events without a Location, so the form must be
// published inside the server's Location (889abb465).
#[tokio::test]
async fn elicitation_forms_are_published_in_the_server_location() {
    use oc_mcp::ElicitationHandler;
    let bus = crate::bus::Bus::new(oc_storage::Database::memory().unwrap());
    let forms = Forms::new(bus.clone());
    let mut events = bus.subscribe();
    let location = oc_schema::types::LocationRef {
        directory: "/project".into(),
        workspace_id: None,
    };
    let elicitation = Arc::new(Elicitation::new(forms.clone(), Some(location.clone())));
    let params = json!({"mode": "form", "message": "Name?", "requestedSchema": {"type": "object", "properties": {"name": {"type": "string"}}}});
    let pending = tokio::spawn({
        let elicitation = elicitation.clone();
        async move {
            elicitation
                .create("srv", params, CancellationToken::new())
                .await
        }
    });
    let created = loop {
        let event = events.recv().await.unwrap();
        if event.kind == "form.created" {
            break event;
        }
    };
    assert_eq!(created.location.as_ref(), Some(&location));
    let id = created.data["form"]["id"].as_str().unwrap().to_string();
    let mut answer = serde_json::Map::new();
    answer.insert("name".into(), json!("Ada"));
    forms.reply(&id, answer).unwrap();
    let replied = loop {
        let event = events.recv().await.unwrap();
        if event.kind == "form.replied" {
            break event;
        }
    };
    assert_eq!(replied.location.as_ref(), Some(&location));
    assert_eq!(
        pending.await.unwrap().unwrap(),
        json!({"action": "accept", "content": {"name": "Ada"}})
    );
}

#[test]
fn enums_become_options() {
    let f = elicitation_field(
        "c",
        &json!({"type": "string", "enum": ["a", "b"], "enumNames": ["A"]}),
        false,
    );
    assert_eq!(
        f["options"],
        json!([{"value": "a", "label": "A"}, {"value": "b", "label": "b"}])
    );
    assert_eq!(f["custom"], json!(false));
    let f = elicitation_field(
        "m",
        &json!({"type": "array", "items": {"anyOf": [{"const": "x", "title": "X"}]}}),
        false,
    );
    assert_eq!(f["type"], "multiselect");
    assert_eq!(f["options"], json!([{"value": "x", "label": "X"}]));
}
