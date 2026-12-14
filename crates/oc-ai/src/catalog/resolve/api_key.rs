//! Authentication classification of catalog packages and model settings.

use crate::catalog::types::{ModelInfo, package_name};
use serde_json::Value;

/// `hasConfiguredAuth`.
pub fn has_configured_auth(model: &ModelInfo) -> bool {
    ["apiKey", "gatewayApiKey", "authToken", "accessToken"]
        .iter()
        .any(|key| {
            model
                .settings
                .as_ref()
                .and_then(|s| s.get(*key))
                .and_then(Value::as_str)
                .map(|v| !v.is_empty())
                .unwrap_or(false)
        })
}

/// `usesAPIKeyAuth`: packages whose auth is a plain API key (keyless when explicitly enabled).
pub fn uses_api_key_auth(package: Option<&str>) -> bool {
    let Some(package) = package else { return false };
    let name = package_name(package);
    matches!(
        name.as_str(),
        "@ai-sdk/openai"
            | "@ai-sdk/anthropic"
            | "@ai-sdk/cerebras"
            | "@ai-sdk/deepinfra"
            | "@ai-sdk/openai-compatible"
            | "@ai-sdk/google"
            | "@ai-sdk/groq"
            | "@ai-sdk/mistral"
            | "@ai-sdk/togetherai"
            | "@ai-sdk/xai"
            | "@openrouter/ai-sdk-provider"
            | "@ai-sdk/azure"
            | "@opencode/ai/providers/openai"
            | "@opencode/ai/providers/anthropic"
            | "@opencode/ai/providers/anthropic-compatible"
            | "@opencode/ai/providers/baseten"
            | "@opencode/ai/providers/cerebras"
            | "@opencode/ai/providers/cloudflare-ai-gateway"
            | "@opencode/ai/providers/cloudflare-workers-ai"
            | "@opencode/ai/providers/deepinfra"
            | "@opencode/ai/providers/deepseek"
            | "@opencode/ai/providers/fireworks"
            | "@opencode/ai/providers/openai-compatible"
            | "@opencode/ai/providers/openai-compatible/decisions"
            | "@opencode/ai/providers/google"
            | "@opencode/ai/providers/google/interactions"
            | "@opencode/ai/providers/groq"
            | "@opencode/ai/providers/mistral"
            | "@opencode/ai/providers/togetherai"
            | "@opencode/ai/providers/vercel-ai-gateway"
            | "@opencode/ai/providers/xai"
            | "@opencode/ai/providers/openrouter"
            | "@opencode/ai/providers/azure"
    ) || name.starts_with("@opencode/ai/providers/openai/")
        || name.starts_with("@opencode/ai/providers/azure/")
}
