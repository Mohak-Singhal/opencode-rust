//! Unit tests for `claude_agent`.

use super::*;
use serde_json::json;
use std::path::Path;

#[test]
fn prices_follow_the_api_provider() {
    assert_eq!(
        price_source(&json!({ "apiProvider": "firstParty" }), None),
        None
    );
    assert_eq!(
        price_source(
            &json!({ "apiProvider": "firstParty", "apiKeySource": "ANTHROPIC_API_KEY" }),
            None
        )
        .as_deref(),
        Some("anthropic")
    );
    assert_eq!(
        price_source(&json!({ "apiProvider": "bedrock" }), None).as_deref(),
        Some("amazon-bedrock")
    );
    assert_eq!(
        price_source(&json!({ "apiProvider": "vertex" }), None).as_deref(),
        Some("google-vertex")
    );
    assert_eq!(
        price_source(&json!({ "apiProvider": "foundry" }), None).as_deref(),
        Some("azure")
    );
    assert_eq!(
        price_source(&json!({ "apiProvider": "bedrock" }), Some("http://gateway")),
        None
    );
    assert_eq!(price_source(&json!({}), None), None);
}

#[test]
fn catalog_keeps_saved_context_windows() {
    let saved = vec![CatalogModel {
        id: "opus".into(),
        name: "Opus".into(),
        efforts: vec![],
        context_window: Some(1_000_000.0),
        resolved_model: None,
    }];
    let models = from_claude(
        &[
            json!({ "value": "default", "displayName": "Default" }),
            json!({ "value": "opus", "displayName": "Opus 5.5", "resolvedModel": "claude-opus-5-5", "supportedEffortLevels": ["low", "max"] }),
            json!({ "value": "haiku", "displayName": "Haiku 5.5", "contextWindow": 200000 }),
        ],
        &saved,
    );
    assert_eq!(
        serde_json::to_value(&models).unwrap(),
        json!([
            { "id": "opus", "name": "Opus 5.5", "efforts": ["low", "max"], "contextWindow": 1000000, "resolvedModel": "claude-opus-5-5" },
            { "id": "haiku", "name": "Haiku 5.5", "efforts": [], "contextWindow": 200000 },
        ])
    );
    let model = to_model(&models[1], None);
    assert_eq!(model.family.as_deref(), Some("claude-haiku"));
    assert_eq!(model.limit.output, 0);
    assert_eq!(to_model(&models[0], None).variants.len(), 2);
}

#[test]
fn connection_environment() {
    let settings =
        json!({ "baseURL": "http://x", "apiKey": "k", "headerTimeout": 5000, "other": 1 });
    let env = connection_env(
        settings.as_object(),
        Some(&json!({ "A": "1", "B": "2" })),
        Some(&json!({ "x": 1 })),
    );
    assert_eq!(
        env,
        vec![
            ("ANTHROPIC_BASE_URL".to_string(), "http://x".to_string()),
            ("ANTHROPIC_API_KEY".into(), "k".into()),
            ("API_TIMEOUT_MS".into(), "5000".into()),
            ("ANTHROPIC_CUSTOM_HEADERS".into(), "A: 1\nB: 2".into()),
            ("CLAUDE_CODE_EXTRA_BODY".into(), "{\"x\":1}".into()),
        ]
    );
}

#[test]
fn config_directories_expand_home_and_keep_rotation_order() {
    let home = Path::new("/users/test");
    let cwd = Path::new("/work/project");
    assert_eq!(
        config_dirs(
            &json!(["~/.claude-one", "../claude-two", 1]),
            Some(home),
            Some(cwd)
        ),
        vec![
            Path::new("/users/test/.claude-one")
                .to_string_lossy()
                .replace('/', &std::path::MAIN_SEPARATOR.to_string()),
            Path::new("/work/claude-two")
                .to_string_lossy()
                .replace('/', &std::path::MAIN_SEPARATOR.to_string()),
        ]
    );
}

#[test]
fn problems() {
    assert_eq!(
        problem(&State::Missing).unwrap().url.as_deref(),
        Some("https://code.claude.com/docs/en/setup")
    );
    assert_eq!(
        problem(&State::Failed("boom".into())).unwrap().message,
        "boom"
    );
    let logged_out = ProbeResult {
        version: None,
        account: json!({ "tokenSource": "none" }),
        models: vec![],
    };
    assert_eq!(
        problem(&State::Ready(logged_out)).unwrap().message,
        "Claude Code is not logged in. Run `claude auth login` in a terminal."
    );
    let logged_in = ProbeResult {
        version: None,
        account: json!({ "email": "a" }),
        models: vec![],
    };
    assert!(problem(&State::Ready(logged_in)).is_none());
}
