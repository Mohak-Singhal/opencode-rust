use super::*;

// ---- integration-options.test.ts ----------------------------------------------------------
#[test]
fn keeps_popular_integrations_first_and_sorts_the_rest_alphabetically() {
    let list = vec![
        integration("mistral", "Mistral", json!({})),
        integration("openai", "OpenAI", json!({})),
        integration("custom-z", "Zebra", json!({})),
        integration("anthropic", "Anthropic", json!({})),
        integration("opencode", "OpenCode Zen", json!({})),
        integration(
            "opencode-go",
            "OpenCode Go",
            json!({ "connections": [{ "type": "credential", "id": "go", "label": "Go", "method": "key" }] }),
        ),
    ];
    assert_eq!(
        ids(&integration_options(&list)),
        [
            "opencode",
            "opencode-go",
            "openai",
            "anthropic",
            "mistral",
            "custom-z"
        ]
    );
}

#[test]
fn hides_opencode_go_until_a_go_key_is_saved() {
    let list = vec![
        integration("opencode", "OpenCode Zen", json!({})),
        integration(
            "opencode-go",
            "OpenCode Go",
            json!({ "connections": [{ "type": "env", "name": "OPENCODE_API_KEY" }] }),
        ),
    ];
    assert_eq!(ids(&integration_options(&list)), ["opencode"]);
}

#[test]
fn offers_key_and_oauth_methods_but_not_environment_discovery() {
    let i = integration(
        "example",
        "Example",
        json!({ "methods": [{ "type": "env", "names": ["EXAMPLE_KEY"] }, { "type": "key", "label": "API key" }, { "type": "oauth", "id": "account", "label": "Account" }] }),
    );
    let types: Vec<String> = connect_methods(&i)
        .iter()
        .map(|m| m["type"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(types, ["oauth", "key"]);
}

#[test]
fn returns_removable_credential_connections_only() {
    let i = integration(
        "example",
        "Example",
        json!({ "connections": [{ "type": "env", "name": "EXAMPLE_KEY" }, { "type": "credential", "method": "key", "id": "cred_1", "label": "Work" }] }),
    );
    assert_eq!(
        credential_connections(&i),
        vec![json!({ "type": "credential", "method": "key", "id": "cred_1", "label": "Work" })]
    );
}

#[test]
fn counts_several_connections() {
    let i = integration(
        "example",
        "Example",
        json!({ "connections": [{ "type": "credential", "method": "key", "id": "cred_1", "label": "Work" }, { "type": "env", "name": "EXAMPLE_KEY" }] }),
    );
    assert_eq!(connection_summary(&i), "2 connections");
    let env = integration(
        "example",
        "Example",
        json!({ "connections": [{ "type": "env", "name": "EXAMPLE_KEY" }] }),
    );
    assert_eq!(connection_summary(&env), "$EXAMPLE_KEY");
    assert_eq!(connection_summary(&integration("x", "X", json!({}))), "");
}

// ---- connected-provider.test.ts ---------------------------------------------------------------
#[test]
fn has_connected_provider_needs_a_connection_or_a_configured_provider() {
    use crate::api::types::{ModelInfo, ProviderInfo};
    let model = |provider: &str, status: &str| ModelInfo {
        provider_id: provider.into(),
        status: status.into(),
        ..Default::default()
    };
    let provider = |id: &str| ProviderInfo {
        id: id.into(),
        ..Default::default()
    };
    let (opencode, ollama) = (model("opencode", "active"), model("ollama", "active"));
    let providers = [provider("opencode"), provider("ollama")];
    type Case<'a> = (&'a str, Vec<Value>, Vec<ProviderInfo>, Vec<ModelInfo>, bool);
    let cases: Vec<Case<'_>> = vec![
        ("nothing listed", vec![], vec![], vec![], false),
        (
            "only OpenCode's keyless models",
            vec![json!({ "connections": [] })],
            providers.to_vec(),
            vec![opencode.clone()],
            false,
        ),
        (
            "a stored credential",
            vec![
                json!({ "connections": [{ "type": "credential", "method": "key", "id": "cred_1", "label": "Work" }] }),
            ],
            vec![],
            vec![],
            true,
        ),
        (
            "a detected environment variable",
            vec![json!({ "connections": [{ "type": "env", "name": "OPENAI_API_KEY" }] })],
            vec![],
            vec![],
            true,
        ),
        (
            "a provider declared only in config",
            vec![],
            providers.to_vec(),
            vec![opencode.clone(), ollama.clone()],
            true,
        ),
        (
            "only deprecated models",
            vec![],
            providers.to_vec(),
            vec![model("ollama", "deprecated")],
            false,
        ),
        (
            "models of a provider that is not listed",
            vec![],
            vec![provider("opencode")],
            vec![ollama.clone()],
            false,
        ),
    ];
    for (name, integrations, providers, models, expected) in cases {
        assert_eq!(
            has_connected_provider(&integrations, &providers, &models),
            expected,
            "{name}"
        );
    }
}

// ---- OpenTUI word wrap ---------------------------------------------------------------------------
#[test]
fn wraps_like_opentui() {
    // Breaks after `? / -` (and other punctuation), never inside `= & _`; a word that does not fit moves
    // to the next line and is broken by characters there.
    let url = "https://auth.openai.com/oauth/authorize?response_type=code&client_id=app_EMoamEEZ73f0CkXaXp7hrann&redirect_uri=x";
    let lines = wrap_opentui(url, 54);
    assert_eq!(lines[0], "https://auth.openai.com/oauth/authorize?");
    assert_eq!(
        lines[1],
        "response_type=code&client_id=app_EMoamEEZ73f0CkXaXp7hr"
    );
    assert_eq!(lines[2], "ann&redirect_uri=x");
    let a = "a".repeat(78);
    assert_eq!(
        wrap_opentui(&format!("{a}.bbbbbbbbbb"), 82),
        [format!("{a}."), "bbbbbbbbbb".to_string()]
    );
    assert_eq!(
        wrap_opentui(&format!("{a}_bbbbbbbbbb"), 82),
        [format!("{a}_bbb"), "bbbbbbb".to_string()]
    );
    assert_eq!(
        wrap_opentui(&format!("{a}(bbbbbbbbbb"), 82),
        [format!("{a}("), "bbbbbbbbbb".to_string()]
    );
    assert_eq!(
        wrap_opentui(
            "Complete authorization in your browser. This window will close automatically.",
            54
        ),
        [
            "Complete authorization in your browser. This window",
            "will close automatically."
        ]
    );
    assert_eq!(wrap_opentui("one\ntwo", 10), ["one", "two"]);
}

#[test]
fn the_list_groups_popular_and_services_with_connection_markers() {
    let mut a = app();
    a.store.location_mut("/work/proj").integrations = Some(catalog());
    a.run_command("provider.connect", None);
    let lines = render(&mut a, 100, 30);
    let joined = lines.join("\n");
    // Upstream 2.1.4 at 100x30: title at the list inset, search, then the groups.
    assert_eq!(
        row(&lines, "Connect an integration"),
        "                        Connect an integration                           esc"
    );
    let y = lines.iter().position(|l| l.contains("Popular")).unwrap();
    let trimmed: Vec<String> = lines[y..y + 7].iter().map(|l| inner(l)).collect();
    assert_eq!(
        trimmed[..3],
        ["Popular", "OpenCode Console", "Anthropic"],
        "{joined}"
    );
    assert!(
        trimmed[3].starts_with("Google") && trimmed[3].ends_with("Sign in required →"),
        "{joined}"
    );
    assert_eq!(trimmed[4..6], ["", "Services"], "{joined}");
    assert_eq!(col(&lines[y], "Popular"), 24);
    // A sign-in problem drops the check mark; an environment variable keeps it, with its name.
    assert!(!row(&lines, "Google").contains('✓'), "{joined}");
    let x = row(&lines, "xAI");
    assert_eq!(col(x, "✓ xAI"), 22, "{x:?}");
    assert_eq!(col(x, "$XAI_API_KEY") + "$XAI_API_KEY".len(), 76, "{x:?}");
    // Environment-only integrations without a saved credential are not listed.
    assert!(!joined.contains("Env Only"), "{joined}");
    let t = a.theme().dialog().clone();
    let buf = frame(&mut a, 100, 30);
    let gy = lines
        .iter()
        .position(|l| l.contains("Sign in required"))
        .unwrap() as u16;
    let gx = col(&lines[gy as usize], "Sign in") as u16;
    assert_eq!(buf[(gx, gy)].fg, t.text.feedback.warning.base.tui());
    let xy = lines.iter().position(|l| l.contains("xAI")).unwrap() as u16;
    assert_eq!(buf[(22, xy)].fg, t.text.feedback.success.base.tui());

    // Search keeps the categories; no match shows upstream's message.
    for c in "zzzq".chars() {
        a.on_key(Stroke::key(&c.to_string()));
    }
    let lines = render(&mut a, 100, 30);
    assert!(
        lines.iter().any(|l| l.trim() == "No integrations found"),
        "{}",
        lines.join("\n")
    );
    a.dialogs.clear();
    a.store.location_mut("/work/proj").integrations = Some(vec![]);
    a.run_command("provider.connect", None);
    let lines = render(&mut a, 100, 30);
    assert!(
        lines
            .iter()
            .any(|l| l.trim() == "No integrations available"),
        "{}",
        lines.join("\n")
    );
}

#[test]
fn keyboard_moves_center_the_selection() {
    let mut a = app();
    let mut list = vec![integration(
        "anthropic",
        "Anthropic",
        json!({ "methods": [{ "type": "key" }] }),
    )];
    for i in 0..30 {
        list.push(integration(
            &format!("svc{i:02}"),
            &format!("Service {i:02}"),
            json!({ "methods": [{ "type": "key" }] }),
        ));
    }
    a.store.location_mut("/work/proj").integrations = Some(list);
    a.run_command("provider.connect", None);
    for _ in 0..9 {
        a.on_key(Stroke::key("down"));
    }
    let lines = render(&mut a, 100, 30);
    // Nine rows (`floor(30 / 2) - 6`) from row 13; the selected row (Service 08) sits in the middle one.
    assert_eq!(inner(&lines[13 + 4]), "Service 08", "{}", lines.join("\n"));
    assert_eq!(inner(&lines[13]), "Service 04", "{}", lines.join("\n"));
}

#[test]
fn accounts_render_with_the_add_row_first_and_the_active_credential_marked() {
    let mut a = app();
    a.store.location_mut("/work/proj").integrations = Some(vec![openai_with_accounts()]);
    a.open_integrations(false, Some("openai".into()), true);
    let lines = render(&mut a, 100, 30);
    let frame = lines.join("\n");
    assert!(
        frame.find("Add account").unwrap() < frame.find("Connected accounts").unwrap(),
        "{frame}"
    );
    assert!(frame.find("Connected accounts").unwrap() < frame.find("Personal").unwrap());
    assert!(frame.find("Personal").unwrap() < frame.find("Work").unwrap());
    assert!(row(&lines, "Personal").contains('●'));
    assert!(!row(&lines, "Work").contains('●'));
    assert!(!frame.contains("OPENAI_API_KEY"));
    // The add row hides the account actions; they show on an account.
    assert!(
        !frame.contains("rename") && !frame.contains("delete"),
        "{frame}"
    );
    a.on_key(Stroke::ctrl("r"));
    a.on_key(Stroke::ctrl("d"));
    assert!(
        render(&mut a, 100, 30)
            .join("\n")
            .contains("Connected accounts")
    );
    a.on_key(Stroke::key("down"));
    let lines = render(&mut a, 100, 30);
    let r = row(&lines, "rename");
    assert_eq!(col(r, "rename ctrl+r  delete ctrl+d"), 24, "{r:?}");
    a.on_key(Stroke::key("up"));
    let frame = render(&mut a, 100, 30).join("\n");
    assert!(
        !frame.contains("rename") && !frame.contains("delete"),
        "{frame}"
    );
}

#[test]
fn delete_asks_for_a_second_press_and_moving_cancels_it() {
    let mut a = app();
    a.store.location_mut("/work/proj").integrations = Some(vec![openai_with_accounts()]);
    a.open_integrations(false, Some("openai".into()), true);
    a.on_key(Stroke::key("down"));
    a.on_key(Stroke::key("down"));
    a.on_key(Stroke::ctrl("d"));
    let lines = render(&mut a, 100, 30);
    let r = row(&lines, "again to confirm");
    assert_eq!(inner(r), "Press ctrl+d again to confirm");
    let t = a.theme().dialog().clone();
    let buf = frame(&mut a, 100, 30);
    let y = lines
        .iter()
        .position(|l| l.contains("again to confirm"))
        .unwrap() as u16;
    assert_eq!(
        buf[(30, y)].bg,
        t.background.action.destructive.focused.tui()
    );
    assert_eq!(buf[(30, y)].fg, t.text.action.destructive.focused.tui());
    a.on_key(Stroke::key("up"));
    let frame = render(&mut a, 100, 30).join("\n");
    assert!(
        !frame.contains("again to confirm") && frame.contains("Work"),
        "{frame}"
    );
}

#[test]
fn methods_list_api_keys_last_and_a_single_method_opens_directly() {
    let mut a = app();
    a.store.location_mut("/work/proj").integrations = Some(catalog());
    a.run_command("provider.connect", None);
    for c in "console".chars() {
        a.on_key(Stroke::key(&c.to_string()));
    }
    a.on_key(Stroke::key("return"));
    let lines = render(&mut a, 100, 30);
    assert_eq!(
        inner(row(&lines, "Connect OpenCode Console")),
        format!("Connect OpenCode Console{}esc", " ".repeat(25))
    );
    let y = lines
        .iter()
        .position(|l| l.contains("OpenCode Console account"))
        .unwrap();
    assert_eq!(inner(&lines[y + 1]), "API key (service account)");
    a.on_key(Stroke::key("escape"));
    a.run_command("provider.connect", None);
    for c in "anthropic".chars() {
        a.on_key(Stroke::key(&c.to_string()));
    }
    a.on_key(Stroke::key("return"));
    let lines = render(&mut a, 100, 30);
    // `Connect Anthropic`, then the input right under the blank row (no description box).
    let y = lines
        .iter()
        .position(|l| l.contains("Connect Anthropic"))
        .unwrap();
    assert_eq!(inner(&lines[y + 2]), "API key", "{}", lines.join("\n"));
    assert_eq!(inner(&lines[y + 4]), "submit enter");
}

#[test]
fn text_fields_without_a_description_have_no_empty_row_and_validate() {
    let mut a = app();
    let azure = json!({ "id": "azure", "name": "Azure", "methods": [{ "type": "key", "label": "API key", "form": [{ "key": "resourceName", "placeholder": "e.g. my-models", "required": true, "title": "Enter Azure Resource Name", "type": "string" }] }], "connections": [] });
    a.store.location_mut("/work/proj").integrations = Some(vec![azure]);
    a.open_integrations(false, Some("azure".into()), true);
    let lines = render(&mut a, 100, 30);
    let y = lines
        .iter()
        .position(|l| l.contains("Enter Azure Resource Name"))
        .unwrap();
    // 2.4.1 (#64944): without a description or an error there is no description box, so no extra row.
    assert!(inner(&lines[y + 1]).is_empty(), "{}", lines.join("\n"));
    assert_eq!(inner(&lines[y + 2]), "e.g. my-models");
    assert_eq!(inner(&lines[y + 4]), "submit enter");
    a.on_key(Stroke::key("return"));
    let lines = render(&mut a, 100, 30);
    assert_eq!(inner(&lines[y + 2]), "Answer required");
    assert_eq!(inner(&lines[y + 4]), "e.g. my-models");
    for c in "my-models".chars() {
        a.on_key(Stroke::key(&c.to_string()));
    }
    a.on_key(Stroke::key("return"));
    let lines = render(&mut a, 100, 30);
    // Then the API key prompt, titled by the method's label.
    assert!(
        row(&lines, "API key").contains("esc"),
        "{}",
        lines.join("\n")
    );
}

#[test]
fn hidden_fields_take_their_defaults_and_when_conditions_need_an_answer() {
    let mut a = app();
    let copilot = json!({ "id": "github-copilot", "name": "GitHub Copilot", "methods": [{ "type": "oauth", "id": "device", "label": "Login with GitHub Copilot", "form": [
        { "key": "deploymentType", "options": [{ "description": "Public", "label": "GitHub.com", "value": "github.com" }, { "description": "Data residency or self-hosted", "label": "GitHub Enterprise", "value": "enterprise" }], "required": true, "title": "Select GitHub deployment type", "type": "string" },
        { "key": "enterpriseUrl", "placeholder": "company.ghe.com or https://company.ghe.com", "required": true, "title": "Enter your GitHub Enterprise URL or domain", "type": "string", "when": [{ "key": "deploymentType", "op": "eq", "value": "enterprise" }] },
        { "key": "server", "type": "string", "hidden": true, "default": "https://example.com" },
    ] }], "connections": [] });
    a.store.location_mut("/work/proj").integrations = Some(vec![copilot]);
    a.open_integrations(false, Some("github-copilot".into()), true);
    let lines = render(&mut a, 100, 30);
    assert_eq!(row(&lines, "GitHub.com").trim(), "GitHub.com Public");
    assert_eq!(
        row(&lines, "GitHub Enterprise")
            .trim()
            .trim_start_matches('┃')
            .trim(),
        "GitHub Enterprise Data residency or self-hosted"
    );
    // github.com skips the enterprise URL; the hidden field adds its default.
    a.on_key(Stroke::key("return"));
    let lines = render(&mut a, 100, 30);
    assert!(
        lines.iter().any(|l| l.trim() == "Starting authorization…"),
        "{}",
        lines.join("\n")
    );
}

#[test]
fn choice_fields_number_their_rows() {
    let mut a = app();
    let bedrock = json!({ "id": "amazon-bedrock", "name": "Amazon Bedrock", "methods": [{ "type": "external", "id": "aws-profile", "label": "AWS profile (SSO or named profile)", "form": [
        { "custom": true, "description": "No profiles found in your AWS configuration.", "key": "profile", "minLength": 1, "options": [], "pattern": "\\S", "placeholder": "Profile name", "required": true, "title": "AWS profile", "type": "string" }
    ] }], "connections": [] });
    a.store.location_mut("/work/proj").integrations = Some(vec![bedrock]);
    a.open_integrations(false, Some("amazon-bedrock".into()), true);
    let lines = render(&mut a, 100, 30);
    // Upstream 2.1.4 at 100x30.
    let y = lines
        .iter()
        .position(|l| l.contains("AWS profile"))
        .unwrap();
    assert_eq!(
        lines[y].trim_end(),
        "                       AWS profile                                        esc"
    );
    assert_eq!(
        inner(&lines[y + 2]),
        "No profiles found in your AWS configuration."
    );
    assert_eq!(inner(&lines[y + 4]), "1. Type your own answer");
    assert_eq!(
        inner(&lines[y + 6]),
        "select ↑/↓  confirm enter  cancel esc"
    );
    a.on_key(Stroke::key("return"));
    a.on_key(Stroke::key("return"));
    let lines = render(&mut a, 100, 30);
    assert_eq!(inner(&lines[y + 4]), "1. Profile name");
    assert_eq!(inner(&lines[y + 6]), "Answer required");
    assert_eq!(inner(&lines[y + 8]), "submit enter  back esc");
    for c in "dev".chars() {
        a.on_key(Stroke::key(&c.to_string()));
    }
    let lines = render(&mut a, 100, 30);
    assert_eq!(inner(&lines[y + 4]), "1. dev");
    a.on_key(Stroke::key("escape"));
    let lines = render(&mut a, 100, 30);
    assert_eq!(inner(&lines[y + 4]), "1. dev");
    assert_eq!(
        inner(&lines[y + 6]),
        "select ↑/↓  confirm enter  cancel esc"
    );
    a.on_key(Stroke::key("escape"));
    assert!(a.dialogs.is_empty());
}
