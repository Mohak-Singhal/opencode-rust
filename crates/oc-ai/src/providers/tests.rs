//! Unit tests for `crate::providers`.

use super::*;

fn settings(v: Value) -> Object {
    v.as_object().unwrap().clone()
}

#[test]
fn builds_known_packages() {
    let m = language_model(
        "@opencode/ai/providers/anthropic",
        "claude-sonnet-4-5",
        &settings(json!({"apiKey": "k", "thinking": {"type": "adaptive"}})),
    )
    .unwrap();
    assert_eq!(m.route.id, "anthropic-messages");
    assert_eq!(m.provider, "anthropic");
    assert_eq!(
        m.route.defaults.provider_options.as_ref().unwrap()["thinking"],
        json!({"type": "adaptive"})
    );
    let m = language_model(
        "@opencode/ai/providers/openai",
        "gpt-5",
        &settings(json!({"apiKey": "k"})),
    )
    .unwrap();
    assert_eq!(m.route.id, "openai-responses");
    let po = m.route.defaults.provider_options.clone().unwrap();
    assert_eq!(po["reasoningEffort"], "medium");
    assert_eq!(po["store"], false);
    let m = language_model(
        "@opencode/ai/providers/openai-compatible",
        "llama",
        &settings(json!({"baseURL": "http://localhost:1234/v1", "provider": "lmstudio"})),
    )
    .unwrap();
    assert_eq!(m.route.provider_metadata_key.as_deref(), Some("lmstudio"));
    assert_eq!(m.provider, "lmstudio");
    let err = language_model("@opencode/ai/providers/azure", "gpt", &Object::new()).unwrap_err();
    assert_eq!(err.message, "Azure requires resourceName or baseURL");
    let err = language_model(
        "@opencode/ai/providers/anthropic",
        "c",
        &settings(json!({"apiKey": "a", "authToken": "b"})),
    )
    .unwrap_err();
    assert_eq!(
        err.message,
        "Anthropic apiKey cannot be combined with authToken"
    );
    let m = language_model(
        "@opencode/ai/providers/azure",
        "gpt-5",
        &settings(json!({"resourceName": "res"})),
    )
    .unwrap();
    assert_eq!(
        m.route.endpoint.base_url.as_deref(),
        Some("https://res.openai.azure.com/openai/v1")
    );
    assert_eq!(m.route.endpoint.query["api-version"], "v1");
    let m = language_model(
        "@opencode/ai/providers/amazon-bedrock",
        "anthropic.claude",
        &settings(json!({"region": "eu-west-1", "apiKey": "x"})),
    )
    .unwrap();
    assert_eq!(
        m.route.endpoint.base_url.as_deref(),
        Some("https://bedrock-runtime.eu-west-1.amazonaws.com")
    );
    assert_eq!(m.provider, "amazon-bedrock");
    assert_eq!(m.route.provider_metadata_key.as_deref(), Some("bedrock"));
    for package in crate::catalog::types::BUILTIN_PACKAGES {
        let s = settings(
            json!({"apiKey": "k", "baseURL": "https://example.test/v1", "region": "us-east-1", "resourceName": "r", "accountId": "a", "project": "p"}),
        );
        let result = language_model(package, "model-x", &s);
        if package.contains("google-vertex")
            && package != &"@opencode/ai/providers/google-vertex"
            && !package.ends_with("gemini")
            && !package.ends_with("interactions")
        {
            continue; // API keys rejected
        }
        assert!(result.is_ok(), "{package}: {:?}", result.err());
    }
}
