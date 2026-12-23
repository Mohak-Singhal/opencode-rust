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

#[test]
fn azure_and_google_vertex_decision_packages_dispatch() {
    let azure = crate::providers::media::decision_model(
        "@opencode/ai/providers/azure/decisions",
        "gpt-5",
        &settings(json!({
            "apiKey": "azure-key",
            "resourceName": "acme",
            "apiVersion": "2025-01-01",
            "queryParams": {"api-version": "v1", "extra": "yes"}
        })),
    )
    .expect("azure/decisions is a decision package")
    .unwrap();
    assert_eq!(azure.provider, "azure");
    assert_eq!(
        azure.route.endpoint.base_url.as_deref(),
        Some("https://acme.openai.azure.com/openai/v1")
    );
    assert_eq!(
        azure.http.as_ref().unwrap().query.as_ref().unwrap()["extra"],
        "yes"
    );

    let azure_token = crate::providers::media::decision_model(
        "@opencode/ai/providers/azure/decisions",
        "gpt-5",
        &settings(json!({
            "apiKey": false,
            "baseURL": "https://acme.openai.azure.com/openai",
            "headers": {"authorization": "Bearer entra-token"}
        })),
    )
    .expect("azure/decisions accepts caller-provided Entra auth")
    .unwrap();
    assert_eq!(
        azure_token.route.headers.as_ref().unwrap()["authorization"],
        "Bearer entra-token"
    );

    let vertex = crate::providers::media::decision_model(
        "@opencode/ai/providers/google-vertex/decisions",
        "gemini-2.5-pro",
        &settings(json!({
            "accessToken": "vertex-token",
            "project": "parity-project",
            "location": "us-central1"
        })),
    )
    .expect("google-vertex/decisions is a decision package")
    .unwrap();
    assert_eq!(vertex.provider, "google-vertex");
    assert_eq!(
        vertex.route.endpoint.base_url.as_deref(),
        Some(
            "https://us-central1-aiplatform.googleapis.com/v1beta1/projects/parity-project/locations/us-central1"
        )
    );
}

/// Phase 6 (v2.6.3 parity): `deepinfra/images` and `openai/decisions` are generated upstream
/// entrypoints the Rust dispatch previously returned `None` for, and neither was in
/// `CATALOG_PACKAGES`, so models.dev models naming them were filtered out of the catalog.
#[test]
fn deepinfra_images_and_openai_decisions_dispatch() {
    assert!(
        crate::catalog::types::CATALOG_PACKAGES
            .contains(&"@opencode/ai/providers/deepinfra/images")
    );
    assert!(
        crate::catalog::types::CATALOG_PACKAGES
            .contains(&"@opencode/ai/providers/openai/decisions")
    );

    let m = crate::providers::media::image_model(
        "@opencode/ai/providers/deepinfra/images",
        "PrunaAI/p-image-Edit",
        &settings(json!({"apiKey": "k"})),
    )
    .expect("deepinfra/images is an image package")
    .unwrap();
    assert_eq!(m.provider, "deepinfra");
    assert_eq!(
        m.route.endpoint.base_url.as_deref(),
        Some("https://api.deepinfra.com/v1/openai")
    );
    // A custom baseURL without the suffix gains `/openai`, mirroring upstream `Endpoint.trimBaseUrl`.
    let m = crate::providers::media::image_model(
        "@opencode/ai/providers/deepinfra/images",
        "PrunaAI/p-image-Edit",
        &settings(json!({"apiKey": "k", "baseURL": "https://proxy.example/v1/"})),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        m.route.endpoint.base_url.as_deref(),
        Some("https://proxy.example/v1/openai")
    );

    let d = crate::providers::media::decision_model(
        "@opencode/ai/providers/openai/decisions",
        "gpt-6-luna",
        &settings(json!({"apiKey": "k", "organization": "org-1", "queryParams": {"a": "b"}})),
    )
    .expect("openai/decisions is a decision package")
    .unwrap();
    assert_eq!(d.provider, "openai");
    assert_eq!(
        d.route.endpoint.base_url.as_deref(),
        Some("https://api.openai.com/v1")
    );
    assert_eq!(
        d.route.headers.as_ref().unwrap()["OpenAI-Organization"],
        "org-1"
    );
    assert_eq!(
        d.route.http.as_ref().unwrap().query.as_ref().unwrap()["a"],
        "b"
    );
}
