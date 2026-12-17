use super::*;

#[test]
fn the_sidebar_offers_the_getting_started_card_until_something_connects() {
    let mut a = app();
    super::tests::session(&mut a);
    a.store.location_mut("/work/proj").integrations = Some(catalog().into_iter().take(1).collect());
    // 2.4.1: it waits for the providers and models too.
    a.store.location_mut("/work/proj").providers = None;
    assert!(
        !render(&mut a, 170, 40)
            .join("\n")
            .contains("Getting started")
    );
    a.store.location_mut("/work/proj").providers = Some(vec![]);
    a.store.location_mut("/work/proj").models = Some(vec![]);
    let lines = render(&mut a, 170, 40);
    let joined = lines.join("\n");
    // Upstream 2.1.4: the card ends two rows above the location, with its notes wrapped in the sidebar.
    let y = lines
        .iter()
        .position(|l| l.contains("Getting started"))
        .unwrap_or_else(|| panic!("{joined}"));
    let trimmed: Vec<String> = lines[y..y + 10]
        .iter()
        .map(|l| {
            l.split("  ")
                .filter(|p| !p.trim().is_empty())
                .last()
                .unwrap_or("")
                .trim()
                .to_string()
        })
        .collect();
    assert!(
        lines[y]
            .trim_end()
            .ends_with("⬖ Getting started                ✕"),
        "{joined}"
    );
    assert_eq!(
        trimmed[2..4],
        [
            "OpenCode includes free models so",
            "you can start immediately."
        ],
        "{joined}"
    );
    assert_eq!(
        trimmed[5..8],
        [
            "Connect from 75+ providers to",
            "use other models, including",
            "Claude, GPT, Gemini etc"
        ],
        "{joined}"
    );
    assert!(
        lines[y + 9]
            .trim_end()
            .ends_with("Connect provider        /connect"),
        "{joined}"
    );
    // Under 22 rows, with a provider declared only in config (2.4.1), or once dismissed, it is gone.
    assert!(
        !render(&mut a, 170, 21)
            .join("\n")
            .contains("Getting started")
    );
    use crate::api::types::{ModelInfo, ProviderInfo};
    a.store.location_mut("/work/proj").providers = Some(vec![ProviderInfo {
        id: "ollama".into(),
        ..Default::default()
    }]);
    a.store.location_mut("/work/proj").models = Some(vec![ModelInfo {
        id: "llama".into(),
        provider_id: "ollama".into(),
        status: "active".into(),
        ..Default::default()
    }]);
    assert!(
        !render(&mut a, 170, 40)
            .join("\n")
            .contains("Getting started")
    );
    a.store.location_mut("/work/proj").providers = Some(vec![]);
    a.onboarding_click("dismiss");
    assert!(
        !render(&mut a, 170, 40)
            .join("\n")
            .contains("Getting started")
    );
    let _ = std::fs::remove_dir_all(&a.keyed.dir);
}

#[test]
fn a_prompt_without_a_model_opens_the_integrations() {
    let mut a = app();
    a.store.location_mut("/work/proj").integrations = Some(catalog().into_iter().take(1).collect());
    a.store.location_mut("/work/proj").models = Some(vec![]);
    a.default_model = None;
    a.editor.insert("hello");
    a.submit("steer");
    assert_eq!(
        a.toast.as_ref().map(|t| t.message.as_str()),
        Some("Connect an integration to send prompts")
    );
    assert_eq!(
        a.dialogs.last().and_then(|d| match &d.body {
            crate::ui::dialog::Body::Select(s) => Some(s.title.clone()),
            _ => None,
        }),
        Some("Connect an integration".to_string())
    );
}

#[test]
fn an_mcp_server_that_needs_a_sign_in_enters_its_integration() {
    let mut a = app();
    let loc = a.store.location_mut("/work/proj");
    loc.mcp = Some(vec![
        McpServer {
            name: "linear".into(),
            status: McpStatus {
                status: "needs_auth".into(),
                error: Some("Sign in".into()),
            },
            integration_id: Some("mcp-linear".into()),
        },
        McpServer {
            name: "local".into(),
            status: McpStatus {
                status: "needs_auth".into(),
                error: None,
            },
            integration_id: None,
        },
    ]);
    loc.integrations = Some(vec![
        json!({ "id": "mcp-linear", "name": "Linear", "metadata": { "source": "mcp" }, "methods": [{ "type": "oauth", "id": "oauth", "label": "Sign in to Linear" }], "connections": [] }),
    ]);
    a.run_command("mcp.list", None);
    a.on_key(Stroke::key("return"));
    // One method: straight to its sign-in, without the integration list.
    assert_eq!(a.integration_top_step(), Some("waiting"));
    let lines = render(&mut a, 100, 30);
    assert!(
        lines
            .iter()
            .any(|l| inner(l) == format!("Sign in to Linear{}esc", " ".repeat(54 - 17 - 3))),
        "{}",
        lines.join("\n")
    );
    // A server without an integration keeps the old behavior.
    a.dialogs.clear();
    assert!(!a.mcp_sign_in("local"));
}

#[test]
fn leaves_mcp_integrations_out_of_the_connect_menu() {
    let mut a = app();
    a.store.location_mut("/work/proj").integrations = Some(menu_catalog());
    a.open_integrations(false, None, false);
    let frame = render(&mut a, 100, 30).join("\n");
    assert!(frame.contains("OpenAI"), "{frame}");
    assert!(!frame.contains("Linear"), "{frame}");
    assert!(!frame.contains("MCP"), "{frame}");
    assert_eq!(ids(&listed_integrations(&menu_catalog(), None)), ["openai"]);
}

#[test]
fn still_offers_an_mcp_integration_when_the_mcp_dialog_asks_for_it() {
    let mut a = app();
    a.store.location_mut("/work/proj").integrations = Some(menu_catalog());
    a.open_integrations(false, Some("linear".into()), false);
    let frame = render(&mut a, 100, 30).join("\n");
    assert!(frame.contains("Linear"), "{frame}");
    assert!(!frame.contains("OpenAI"), "{frame}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opens_the_key_prompt_from_the_add_row_and_sends_hidden_defaults() {
    let state: Shared = Arc::new(Mutex::new(MockState {
        accounts: accounts(),
        ..Default::default()
    }));
    state.lock().unwrap().form = Some(json!([
        { "type": "string", "key": "server", "title": "Console URL", "hidden": true, "default": "https://example.com/console" },
        { "type": "string", "key": "optional", "hidden": true },
    ]));
    let (mut a, mut rx) = flow_app(&state).await;
    a.open_integrations(false, Some("openai".into()), true);
    a.on_key(Stroke::key("return"));
    let frame = render(&mut a, 100, 30).join("\n");
    assert!(
        frame.contains("API key")
            && !frame.contains("Connected accounts")
            && !frame.contains("Console URL"),
        "{frame}"
    );
    assert!(requests(&state).is_empty());
    for c in "test-key".chars() {
        a.on_key(Stroke::key(&c.to_string()));
    }
    a.on_key(Stroke::key("return"));
    drive_until(&mut a, &mut rx, 3000, |a| {
        a.toast
            .as_ref()
            .is_some_and(|t| t.message == "Connected OpenAI")
    })
    .await;
    let log = state.lock().unwrap().log.clone();
    let key = log
        .iter()
        .find(|r| r.path == "/api/integration/openai/connect/key")
        .unwrap();
    assert_eq!(
        key.body,
        json!({ "key": "test-key", "answer": { "server": "https://example.com/console" } })
    );
    assert_eq!(key.query, "location%5Bdirectory%5D=%2Fwork%2Fproj");
    // Without `onConnected` the dialog closes; the catalogs were reloaded.
    assert!(a.dialogs.is_empty());
    let reads = state.lock().unwrap().reads.clone();
    assert_eq!(
        (
            reads.get("integration"),
            reads.get("model"),
            reads.get("provider")
        ),
        (Some(&1), Some(&1), Some(&1))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn switches_rename_and_delete_accounts() {
    let state: Shared = Arc::new(Mutex::new(MockState {
        accounts: accounts(),
        ..Default::default()
    }));
    let (mut a, mut rx) = flow_app(&state).await;
    a.open_integrations(false, Some("openai".into()), true);

    // Selecting the active account does nothing.
    a.on_key(Stroke::key("down"));
    a.on_key(Stroke::key("return"));
    drive_until(&mut a, &mut rx, 300, |_| false).await;
    assert!(requests(&state).is_empty());

    // Enter on another account activates it; `credential.switched` moves the marker without a refetch.
    a.on_key(Stroke::key("down"));
    a.on_key(Stroke::key("return"));
    drive_until(&mut a, &mut rx, 2000, |_| requests(&state).len() == 1).await;
    assert_eq!(
        requests(&state),
        [(
            "POST".to_string(),
            "/api/credential/cred_work/activate".to_string()
        )]
    );
    assert_eq!(
        state.lock().unwrap().log.last().unwrap().query,
        "",
        "credential routes are not location scoped"
    );
    a.on_event(event(
        "credential.switched",
        json!({ "integrationID": "openai", "credentialID": "cred_work" }),
    ));
    drive_until(&mut a, &mut rx, 2000, |_| {
        state.lock().unwrap().reads.contains_key("provider")
    })
    .await;
    let lines = render(&mut a, 100, 30);
    assert!(
        row(&lines, "Work").contains('●') && !row(&lines, "Personal").contains('●'),
        "{}",
        lines.join("\n")
    );
    assert_eq!(state.lock().unwrap().reads.get("integration"), None);

    // Rename through a prefilled prompt; the account manager comes back.
    a.on_key(Stroke::ctrl("r"));
    match &a.dialogs.last().unwrap().body {
        crate::ui::dialog::Body::Prompt(p) => assert_eq!(
            (p.title.as_str(), p.value.as_str()),
            ("Rename account", "Work")
        ),
        other => panic!("{other:?}"),
    }
    for c in " Account".chars() {
        a.on_key(Stroke::key(&c.to_string()));
    }
    a.on_key(Stroke::key("return"));
    drive_until(&mut a, &mut rx, 2000, |a| {
        matches!(
            a.dialogs.last().map(|d| &d.body),
            Some(crate::ui::dialog::Body::Select(_))
        )
    })
    .await;
    assert_eq!(
        state
            .lock()
            .unwrap()
            .log
            .iter()
            .find(|r| r.method == "PATCH")
            .unwrap()
            .body,
        json!({ "label": "Work Account" })
    );
    a.on_event(event("credential.updated", json!({})));
    drive_until(&mut a, &mut rx, 2000, |a| {
        titles(a).iter().any(|t| t == "Work Account")
    })
    .await;

    // Delete needs a second press and keeps the manager while an account remains; renaming during the
    // confirmation renames the label, not the message.
    a.on_key(Stroke::key("down"));
    a.on_key(Stroke::key("down"));
    a.on_key(Stroke::ctrl("d"));
    a.on_key(Stroke::ctrl("r"));
    match &a.dialogs.last().unwrap().body {
        crate::ui::dialog::Body::Prompt(p) => assert_eq!(p.value, "Work Account"),
        other => panic!("{other:?}"),
    }
    a.on_key(Stroke::key("escape"));
    a.open_integrations(false, Some("openai".into()), true);
    a.on_key(Stroke::key("down"));
    a.on_key(Stroke::key("down"));
    let selected = a
        .dialogs
        .last_mut()
        .and_then(|d| d.sel())
        .and_then(|s| s.selected_value());
    assert_eq!(selected.as_deref(), Some("cred_work"));
    a.on_key(Stroke::ctrl("d"));
    assert!(!requests(&state).iter().any(|r| r.0 == "DELETE"));
    a.on_key(Stroke::ctrl("d"));
    drive_until(&mut a, &mut rx, 2000, |_| {
        requests(&state).iter().any(|r| r.0 == "DELETE")
    })
    .await;
    a.on_event(event("credential.updated", json!({})));
    // Under load the list can reload once more after the entry is gone, so also wait for the selection to settle.
    drive_until(&mut a, &mut rx, 5000, |a| {
        !titles(a).iter().any(|t| t.starts_with("Work"))
            && matches!(a.dialogs.last().map(|d| &d.body), Some(crate::ui::dialog::Body::Select(s))
                if s.selected_value().as_deref() == Some("cred_personal"))
    })
    .await;
    let shown = render(&mut a, 100, 30).join("\n");
    assert!(
        shown.contains("Add account") && shown.contains("Personal") && !shown.contains("Work"),
        "{shown}"
    );

    // Deleting the last account says so and closes.
    let selected = a
        .dialogs
        .last_mut()
        .and_then(|d| d.sel())
        .and_then(|s| s.selected_value());
    assert_eq!(selected.as_deref(), Some("cred_personal"));
    a.on_key(Stroke::ctrl("d"));
    a.on_key(Stroke::ctrl("d"));
    drive_until(&mut a, &mut rx, 2000, |a| a.dialogs.is_empty()).await;
    assert_eq!(
        a.toast.as_ref().map(|t| t.message.as_str()),
        Some("Disconnected OpenAI")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn device_sign_in_shows_the_link_copies_the_code_and_cancels_when_closed() {
    let state: Shared = Arc::new(Mutex::new(MockState {
        oauth_mode: "auto".into(),
        ..Default::default()
    }));
    let (mut a, mut rx) = flow_app(&state).await;
    a.open_integrations(true, Some("device".into()), true);
    let lines = render(&mut a, 100, 30);
    let y = lines
        .iter()
        .position(|l| l.contains("Device login"))
        .unwrap();
    assert_eq!(inner(&lines[y + 2]), "Starting authorization…");
    assert!(inner(&lines[y + 3]).is_empty() && inner(&lines[y + 4]).is_empty());
    drive_until(&mut a, &mut rx, 2000, |a| {
        a.integration_top_step() == Some("auto")
    })
    .await;
    let lines = render(&mut a, 100, 30);
    let y = lines
        .iter()
        .position(|l| l.contains("Device login"))
        .unwrap();
    assert_eq!(inner(&lines[y + 2]), "https://example.test/device");
    assert_eq!(inner(&lines[y + 4]), "Enter code: ABCD-12345");
    assert_eq!(inner(&lines[y + 6]), "Waiting for authorization…");
    assert_eq!(inner(&lines[y + 8]), "open o  copy c");
    crate::clipboard::TEST_CLIPBOARD.with(|c| *c.borrow_mut() = None);
    a.on_key(Stroke::key("c"));
    assert_eq!(
        crate::clipboard::TEST_CLIPBOARD
            .with(|c| c.borrow().clone())
            .as_deref(),
        Some("ABCD-12345")
    );
    assert_eq!(
        a.toast.as_ref().map(|t| t.message.as_str()),
        Some("Copied to clipboard")
    );
    a.on_key(Stroke::key("escape"));
    let _ = render(&mut a, 100, 30);
    drive_until(&mut a, &mut rx, 2000, |_| {
        requests(&state).iter().any(|r| r.0 == "DELETE")
    })
    .await;
    assert!(requests(&state).contains(&(
        "DELETE".to_string(),
        "/api/integration/device/connect/oauth/att_1".to_string()
    )));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_completed_sign_in_continues_to_the_models() {
    let state: Shared = Arc::new(Mutex::new(MockState {
        oauth_mode: "auto".into(),
        oauth: vec![
            json!({ "status": "pending" }),
            json!({ "status": "complete" }),
        ],
        ..Default::default()
    }));
    let (mut a, mut rx) = flow_app(&state).await;
    a.open_integrations(true, Some("device".into()), true);
    drive_until(&mut a, &mut rx, 4000, |a| {
        a.toast
            .as_ref()
            .is_some_and(|t| t.message == "Connected Device")
    })
    .await;
    assert_eq!(a.dialogs.last().map(|d| d.purpose.as_str()), Some("model"));
    // Settled: closing the model list cancels nothing.
    a.dialogs.clear();
    let _ = render(&mut a, 100, 30);
    drive_until(&mut a, &mut rx, 300, |_| false).await;
    assert!(!requests(&state).iter().any(|r| r.0 == "DELETE"));

    // A failed or expired attempt closes with a toast.
    state.lock().unwrap().oauth =
        vec![json!({ "status": "failed", "message": "Denied by the user" })];
    a.open_integrations(true, Some("device".into()), true);
    drive_until(&mut a, &mut rx, 3000, |a| a.dialogs.is_empty()).await;
    assert_eq!(
        a.toast
            .as_ref()
            .map(|t| (t.variant.as_str(), t.message.as_str())),
        Some(("error", "Denied by the user"))
    );
    state.lock().unwrap().oauth = vec![json!({ "status": "expired" })];
    a.toast = None;
    a.open_integrations(true, Some("device".into()), true);
    drive_until(&mut a, &mut rx, 3000, |a| a.dialogs.is_empty()).await;
    assert_eq!(
        a.toast.as_ref().map(|t| t.message.as_str()),
        Some("Authorization expired")
    );
}

#[test]
fn model_picker_after_connect_shows_all_models_for_the_integration() {
    let mut a = app();
    let loc = a.store.location_mut("/work/proj");
    loc.providers = Some(vec![
        ProviderInfo {
            id: "example-chat".into(),
            integration_id: Some("example".into()),
            name: "Example Chat".into(),
            ..Default::default()
        },
        ProviderInfo {
            id: "example-embed".into(),
            integration_id: Some("example".into()),
            name: "Example Embed".into(),
            ..Default::default()
        },
        ProviderInfo {
            id: "other-provider".into(),
            integration_id: Some("other".into()),
            name: "Other".into(),
            ..Default::default()
        },
    ]);
    loc.models = Some(vec![
        ModelInfo {
            id: "chat-model".into(),
            provider_id: "example-chat".into(),
            name: "Chat model".into(),
            ..Default::default()
        },
        ModelInfo {
            id: "embed-model".into(),
            provider_id: "example-embed".into(),
            name: "Embed model".into(),
            ..Default::default()
        },
        ModelInfo {
            id: "other-model".into(),
            provider_id: "other-provider".into(),
            name: "Other model".into(),
            ..Default::default()
        },
    ]);

    a.open_model_dialog_for_integration("example".into());
    let options = a.dialogs.last_mut().unwrap().sel().unwrap().options.clone();
    let values: Vec<_> = options.iter().map(|option| option.value.as_str()).collect();
    assert!(values.contains(&"example-chat/chat-model"), "{values:?}");
    assert!(values.contains(&"example-embed/embed-model"), "{values:?}");
    assert!(
        !values.contains(&"other-provider/other-model"),
        "{values:?}"
    );
}
