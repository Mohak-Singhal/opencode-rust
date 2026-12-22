//! Tests for the GitHub Copilot catalog data and plugin.

use super::*;

fn remote(id: &str, extra: Value) -> Value {
    let base = json!({
        "model_picker_enabled": true, "id": id, "name": id, "version": id,
        "capabilities": {"family": "fam", "limits": {"max_output_tokens": 100, "max_prompt_tokens": 1000}, "supports": {"tool_calls": true}},
    });
    crate::json::deep_merge(&base, &extra)
}

#[test]
fn decodes_and_filters_like_the_schema() {
    let body = json!({"data": [
        remote("ok", json!({})),
        remote("disabled", json!({"policy": {"state": "disabled"}})),
        remote("null-endpoints", json!({"supported_endpoints": null})),
        {"id": "no-caps", "name": "x", "version": "x", "model_picker_enabled": true},
        remote("bad-vision", json!({"capabilities": {"limits": {"vision": {"supported_media_types": []}}}})),
    ]});
    let mut no_tools = remote("no-tools", json!({}));
    no_tools["capabilities"]["supports"]
        .as_object_mut()
        .unwrap()
        .remove("tool_calls");
    let mut body = body;
    body["data"].as_array_mut().unwrap().push(no_tools);
    let snapshot = decode_snapshot(&body).unwrap();
    assert_eq!(snapshot.keys().collect::<Vec<_>>(), vec!["ok"]);
    assert!(decode_snapshot(&json!({"models": []})).is_err());
}

#[test]
fn builds_routes_variants_and_prices() {
    let messages = decode_model(&remote(
        "claude",
        json!({"supported_endpoints": ["/v1/messages", "/chat/completions"], "version": "2025-10-01",
               "capabilities": {"supports": {"reasoning_effort": ["low", "high"], "adaptive_thinking": true, "vision": true},
                                "limits": {"vision": {"max_prompt_image_size": 1, "max_prompt_images": 1, "supported_media_types": ["image/png", "application/pdf"]}}},
               "billing": {"token_prices": {"batch_size": 2000000, "default": {"input_price": 3, "output_price": 15, "cache_price": 0.3}}}}),
    ))
    .unwrap();
    let model = build("claude", &messages, "http://x", None);
    assert_eq!(
        model.package.as_deref(),
        Some("@opencode/ai/providers/anthropic")
    );
    assert_eq!(
        serde_json::to_value(&model.settings).unwrap(),
        json!({"baseURL": "http://x/v1"})
    );
    assert_eq!(model.capabilities.input, vec!["text", "image", "pdf"]);
    assert_eq!(
        model.variants[0].settings,
        json!({"thinking": {"type": "adaptive", "display": "summarized"}, "effort": "low"})
            .as_object()
            .cloned()
    );
    assert_eq!(model.cost[0].input, 3.0 * (10_000.0 / 2_000_000.0));
    assert_eq!(model.cost[0].cache.read, 0.3 * (10_000.0 / 2_000_000.0));
    assert_eq!(model.time.released, 1759276800000.0);
    assert_eq!(
        model.limit,
        Limit {
            context: 1000,
            input: Some(1000),
            output: 100
        }
    );

    let budget = decode_model(&remote(
        "haiku",
        json!({"capabilities": {"supports": {"max_thinking_budget": 32000}}}),
    ))
    .unwrap();
    let model = build("haiku", &budget, "http://x", None);
    // No advertised endpoint: by model id (`haiku` → Chat Completions).
    assert_eq!(
        model.package.as_deref(),
        Some("@opencode/ai/providers/openai-compatible")
    );
    assert_eq!(
        serde_json::to_value(&model.settings).unwrap(),
        json!({"baseURL": "http://x"})
    );
    assert_eq!(
        serde_json::to_value(&model.variants).unwrap(),
        json!([{"id": "max", "settings": {"thinking": {"type": "enabled", "budgetTokens": 31999}}},
               {"id": "high", "settings": {"thinking": {"type": "enabled", "budgetTokens": 16000}}}])
    );

    let responses = decode_model(&remote(
        "gpt-5.4",
        json!({"supported_endpoints": ["/responses"], "version": "gpt-5.4-2026-03-05",
        "capabilities": {"supports": {"reasoning_effort": ["low"]}}}),
    ))
    .unwrap();
    let mut template = ModelInfo::default_for(PROVIDER_ID, "gpt-5.4");
    template.name = "GPT-5.4 (catalog)".into();
    template.time.released = 5.0;
    template.settings =
        json!({"baseURL": "https://api.githubcopilot.com", "provider": "github-copilot"})
            .as_object()
            .cloned();
    let model = build("gpt-5.4", &responses, "http://x", Some(&template));
    assert_eq!(model.name, "GPT-5.4 (catalog)");
    assert_eq!(model.time.released, 5.0);
    assert_eq!(
        serde_json::to_value(&model.settings).unwrap(),
        json!({"baseURL": "http://x", "provider": "github-copilot"})
    );
    assert_eq!(
        model.package.as_deref(),
        Some("@opencode/ai/providers/openai-compatible-responses")
    );
    assert_eq!(model.variants[0].settings, json!({"reasoningEffort": "low", "reasoningSummary": "auto", "include": ["reasoning.encrypted_content"]}).as_object().cloned());
}

fn copilot_editor() -> ProviderEditor {
    let mut editor = ProviderEditor::new();
    let mut info = super::super::types::ProviderInfo::empty(PROVIDER_ID);
    info.package = "@opencode/ai/providers/openai-compatible".into();
    let mut claude = ModelInfo::default_for(PROVIDER_ID, "claude-sonnet-4.6");
    claude.package = Some("@opencode/ai/providers/anthropic".into());
    claude.settings = json!({"baseURL": "https://api.githubcopilot.com/v1"})
        .as_object()
        .cloned();
    let gpt = ModelInfo::default_for(PROVIDER_ID, "gpt-5.4");
    let mut responses = ModelInfo::default_for(PROVIDER_ID, "gpt-5.5");
    responses.package = Some("@opencode/ai/providers/openai".into());
    editor.add(
        info,
        vec![
            claude,
            gpt,
            responses,
            ModelInfo::default_for(PROVIDER_ID, CHAT_ALIAS),
        ],
        None,
    );
    editor
}

/// provider-github-copilot.test.ts (2.3.0, #63146): until the first model list arrives, an Enterprise login is
/// served from its own host, or from the endpoint saved with it.
#[test]
fn serves_a_login_from_its_own_endpoint_until_the_first_model_list_arrives() {
    let oauth = |metadata: Value| crate::credentials::CredentialValue::Oauth {
        method_id: "device".into(),
        refresh: "r".into(),
        access: "a".into(),
        expires: 0,
        metadata: metadata.as_object().cloned(),
    };
    let route = |credential: Option<crate::credentials::CredentialValue>| {
        let mut editor = copilot_editor();
        GithubCopilot {
            state: State::default(),
            login: GithubCopilot::login_base_url(credential.as_ref()),
        }
        .providers(&mut editor);
        let settings = editor.get(PROVIDER_ID).unwrap().models["gpt-5.4"]
            .settings
            .clone();
        serde_json::to_value(settings).unwrap()["baseURL"].clone()
    };
    assert_eq!(
        route(Some(oauth(json!({"enterpriseUrl": "company.ghe.com"})))),
        json!("https://copilot-api.company.ghe.com")
    );
    assert_eq!(
        route(Some(oauth(
            json!({"enterpriseUrl": "company.ghe.com", "apiEndpoint": "https://api.tenant.ghe.com"})
        ))),
        json!("https://api.tenant.ghe.com")
    );
    // A key is not a login: the public host.
    assert_eq!(
        route(Some(crate::credentials::CredentialValue::key("k"))),
        json!("https://api.githubcopilot.com")
    );
    // The loaded endpoint wins once the first refresh read it.
    let mut editor = copilot_editor();
    let state = State {
        base_url: Some("https://loaded.test".into()),
        ..State::default()
    };
    GithubCopilot {
        state,
        login: Some("https://login.test".into()),
    }
    .providers(&mut editor);
    assert_eq!(
        serde_json::to_value(&editor.get(PROVIDER_ID).unwrap().models["gpt-5.4"].settings).unwrap()
            ["baseURL"],
        json!("https://loaded.test")
    );
}

#[test]
fn without_a_list_models_follow_their_models_dev_package() {
    // No connection: the default API base. Anthropic means Messages, OpenAI Responses, else by model id.
    let mut editor = copilot_editor();
    GithubCopilot {
        state: State::default(),
        login: None,
    }
    .providers(&mut editor);
    let record = editor.get(PROVIDER_ID).unwrap();
    let claude = &record.models["claude-sonnet-4.6"];
    assert_eq!(
        claude.package.as_deref(),
        Some("@opencode/ai/providers/anthropic")
    );
    assert_eq!(
        serde_json::to_value(&claude.settings).unwrap(),
        json!({"baseURL": "https://api.githubcopilot.com/v1"})
    );
    assert_eq!(
        record.models["gpt-5.4"].package.as_deref(),
        Some("@opencode/ai/providers/openai-compatible-responses")
    );
    assert_eq!(
        serde_json::to_value(&record.models["gpt-5.4"].settings).unwrap(),
        json!({"baseURL": "https://api.githubcopilot.com"})
    );
    assert_eq!(
        record.models["gpt-5.5"].package.as_deref(),
        Some("@opencode/ai/providers/openai-compatible-responses")
    );
    assert_eq!(
        record.models[CHAT_ALIAS].package.as_deref(),
        Some("@opencode/ai/providers/openai-compatible-responses")
    );
    // A connection whose model sync failed: its API base for every model (`/v1` for Messages).
    let mut editor = copilot_editor();
    let state = State {
        base_url: Some("http://x".into()),
        token: Some("t".into()),
        models: None,
        connection: Some("credential:c".into()),
    };
    GithubCopilot { state, login: None }.providers(&mut editor);
    let record = editor.get(PROVIDER_ID).unwrap();
    assert_eq!(
        serde_json::to_value(&record.models["claude-sonnet-4.6"].settings).unwrap(),
        json!({"baseURL": "http://x/v1"})
    );
    assert_eq!(
        serde_json::to_value(&record.models["gpt-5.4"].settings).unwrap(),
        json!({"baseURL": "http://x"})
    );
    assert_eq!(
        serde_json::to_value(&record.models["gpt-5.5"].settings).unwrap(),
        json!({"baseURL": "http://x"})
    );
    assert_eq!(record.source_connection, None);
}

// provider-github-copilot.test.ts "routes models.dev fallback models to native Copilot APIs".
#[test]
fn routes_fallback_models_to_native_copilot_apis() {
    let root = DEFAULT_BASE_URL;
    let messages = (
        "@opencode/ai/providers/anthropic",
        "https://api.githubcopilot.com/v1".to_string(),
    );
    let responses = (
        "@opencode/ai/providers/openai-compatible-responses",
        root.to_string(),
    );
    let chat = ("@opencode/ai/providers/openai-compatible", root.to_string());
    let route = |id: &str, advertised: Option<Endpoint>| {
        let r = route_for(id, advertised, root);
        (r.package, r.base_url)
    };
    assert_eq!(
        route("claude-sonnet-4.5", Some(Endpoint::Messages)),
        messages
    );
    assert_eq!(route("gpt-4.1", Some(Endpoint::Responses)), responses);
    for id in [
        "gpt-5",
        "gpt-5.1-codex",
        "gpt-10",
        "grok-4.5",
        "mai-code-1.1-flash",
    ] {
        assert_eq!(route(id, None), responses, "{id}");
    }
    for id in ["gpt-5-mini", "gpt-4o", "gemini-3.8-flash", "gpt-", "oswe"] {
        assert_eq!(route(id, None), chat, "{id}");
    }
}

// provider-github-copilot.test.ts "routes Auto ...": the account's Auto pool adds the `auto` model, with the
// smallest window of the pool.
#[test]
fn auto_model_from_the_pool() {
    let pick = |id: &str, extra: Value| {
        remote(
            id,
            crate::json::deep_merge(
                &json!({"model_picker_enabled": false, "supported_endpoints": ["/chat/completions"]}),
                &extra,
            ),
        )
    };
    let body = json!({"data": [
        pick("routed", json!({"billing": {"auto_discount": 0.1}, "capabilities": {"limits": {"max_context_window_tokens": 150000}}})),
        pick("other", json!({"billing": {"auto_discount": 0}, "capabilities": {"limits": {"max_prompt_tokens": 64000, "max_output_tokens": 32000}}})),
        pick("fallback", json!({"is_chat_fallback": true})),
    ]});
    let snapshot = decode_snapshot(&body).unwrap();
    assert_eq!(snapshot["fallback"].is_chat_fallback, Some(true));
    assert_eq!(snapshot["routed"].auto_discount, Some(0.1));
    let auto = auto_model("http://x", &snapshot).unwrap();
    assert_eq!(auto.id, AUTO);
    assert_eq!(auto.name, "Auto");
    assert_eq!(
        auto.package.as_deref(),
        Some("@opencode/ai/providers/openai-compatible")
    );
    assert_eq!(
        serde_json::to_value(&auto.settings).unwrap(),
        json!({"baseURL": "http://x"})
    );
    assert_eq!(
        auto.limit,
        Limit {
            context: 64000,
            input: Some(1000),
            output: 100
        }
    );
    assert!(auto.enabled);
    // A mistyped Auto field rejects the entry; no pool, no Auto.
    assert!(decode_model(&pick("bad", json!({"billing": {"auto_discount": "x"}}))).is_none());
    assert!(decode_model(&pick("bad", json!({"is_chat_fallback": 1}))).is_none());
    let plain = decode_snapshot(&json!({"data": [remote("a", json!({}))]})).unwrap();
    assert!(auto_model("http://x", &plain).is_none());
    // The synced catalog lists it after the derived models.
    let mut editor = copilot_editor();
    let state = State {
        base_url: Some("http://x".into()),
        token: None,
        models: Some(Arc::new(snapshot)),
        connection: None,
    };
    GithubCopilot { state, login: None }.providers(&mut editor);
    let record = editor.get(PROVIDER_ID).unwrap();
    assert_eq!(
        record.models.keys().collect::<Vec<_>>(),
        vec!["routed", "other", "fallback", "auto"]
    );
}

#[test]
fn a_synced_list_replaces_the_inventory_for_its_connection() {
    let mut editor = copilot_editor();
    let snapshot = decode_snapshot(&json!({"data": [remote("gpt-5.4", json!({"supported_endpoints": ["/responses"]})), remote("new", json!({}))]})).unwrap();
    let state = State {
        base_url: Some("http://x".into()),
        token: None,
        models: Some(Arc::new(snapshot)),
        connection: Some("credential:c".into()),
    };
    GithubCopilot { state, login: None }.providers(&mut editor);
    let record = editor.get(PROVIDER_ID).unwrap();
    assert_eq!(
        record.models.keys().collect::<Vec<_>>(),
        vec!["gpt-5.4", "new"]
    );
    assert_eq!(record.source_connection.as_deref(), Some("credential:c"));
    assert_eq!(
        record.provider.package,
        "@opencode/ai/providers/openai-compatible"
    );
}

#[test]
fn derive_keeps_templates_with_remote_models_and_appends_the_rest() {
    let snapshot =
        decode_snapshot(&json!({"data": [remote("b", json!({})), remote("c", json!({}))]}))
            .unwrap();
    let mut alias = ModelInfo::default_for(PROVIDER_ID, "alias");
    alias.model_id = "b".into();
    let existing = vec![
        ModelInfo::default_for(PROVIDER_ID, "a"),
        alias,
        ModelInfo::default_for(PROVIDER_ID, "c"),
    ];
    let derived = derive("http://x", &snapshot, &existing);
    let ids: Vec<(&str, &str)> = derived
        .iter()
        .map(|m| (m.id.as_str(), m.model_id.as_str()))
        .collect();
    assert_eq!(ids, vec![("alias", "b"), ("c", "c"), ("b", "b")]);
}

#[test]
fn decodes_and_builds_image_models_and_excludes_from_auto_pool() {
    let body = json!({"data": [
        {
            "model_picker_enabled": false,
            "id": "gpt-image-1",
            "name": "GPT Image 1",
            "version": "2026-01-01",
            "supported_endpoints": ["/v1/images/generations", "/v1/images/edits"],
            "billing": {"auto_discount": 0.1},
            "capabilities": {"type": "image", "family": "gpt-image", "supports": {}}
        },
        {
            "model_picker_enabled": false,
            "id": "img-no-gen",
            "name": "No Gen",
            "version": "2026-01-01",
            "supported_endpoints": ["/v1/images/edits"],
            "capabilities": {"type": "image", "family": "gpt-image", "supports": {}}
        },
        remote("chat", json!({})),
    ]});
    let snapshot = decode_snapshot(&body).unwrap();
    assert_eq!(
        snapshot.keys().collect::<Vec<_>>(),
        vec!["gpt-image-1", "chat"]
    );
    assert!(!is_chat(&snapshot["gpt-image-1"]));
    assert!(is_chat(&snapshot["chat"]));
    // Image models never enter the Auto pool.
    assert!(auto_model("http://x", &snapshot).is_none());

    let built = build("gpt-image-1", &snapshot["gpt-image-1"], "http://x", None);
    assert_eq!(built.kind.as_deref(), Some("image"));
    assert_eq!(
        built.package.as_deref(),
        Some("@opencode/ai/providers/openai-compatible/images")
    );
    assert_eq!(
        serde_json::to_value(&built.settings).unwrap(),
        json!({"baseURL": "http://x/v1"})
    );
    assert!(!built.capabilities.tools);
    assert_eq!(built.capabilities.input, vec!["text", "image"]);
    assert_eq!(built.capabilities.output, vec!["image"]);
    assert!(built.enabled);
    assert!(built.variants.is_empty());
}
