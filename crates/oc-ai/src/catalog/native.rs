//! AI SDK npm package → native `@opencode/ai/providers/*` entrypoint mapping and settings translation
//! (`packages/core/src/aisdk-native.ts`).

use super::types::{BUILTIN_PACKAGES, is_aisdk, package_name};
use crate::json::Object;
use serde_json::Value;

const OPENAI_COMPATIBLE: &str = "@opencode/ai/providers/openai-compatible";
const BEDROCK: &str = "@opencode/ai/providers/amazon-bedrock";
const OPENROUTER: &str = "@opencode/ai/providers/openrouter";

/// npm package → native entrypoint (`PACKAGES`).
pub const PACKAGES: &[(&str, &str)] = &[
    (
        "@ai-sdk/amazon-bedrock",
        "@opencode/ai/providers/amazon-bedrock",
    ),
    ("@ai-sdk/alibaba", "@opencode/ai/providers/alibaba/chat"),
    ("@ai-sdk/anthropic", "@opencode/ai/providers/anthropic"),
    ("@ai-sdk/azure", "@opencode/ai/providers/azure/responses"),
    ("@ai-sdk/cerebras", "@opencode/ai/providers/cerebras"),
    ("@ai-sdk/cohere", "@opencode/ai/providers/cohere"),
    ("@ai-sdk/deepinfra", "@opencode/ai/providers/deepinfra"),
    ("@ai-sdk/google", "@opencode/ai/providers/google"),
    (
        "@ai-sdk/google-vertex",
        "@opencode/ai/providers/google-vertex",
    ),
    (
        "@ai-sdk/google-vertex/anthropic",
        "@opencode/ai/providers/google-vertex/messages",
    ),
    ("@ai-sdk/groq", "@opencode/ai/providers/groq"),
    ("@ai-sdk/mistral", "@opencode/ai/providers/mistral"),
    ("@ai-sdk/openai", "@opencode/ai/providers/openai"),
    (
        "@ai-sdk/openai-compatible",
        "@opencode/ai/providers/openai-compatible",
    ),
    ("@ai-sdk/togetherai", "@opencode/ai/providers/togetherai"),
    ("@ai-sdk/xai", "@opencode/ai/providers/xai"),
    (
        "@ai-sdk/gateway",
        "@opencode/ai/providers/vercel-ai-gateway",
    ),
    (
        "@openrouter/ai-sdk-provider",
        "@opencode/ai/providers/openrouter",
    ),
    (
        "ai-gateway-provider",
        "@opencode/ai/providers/cloudflare-ai-gateway",
    ),
    ("venice-ai-sdk-provider", "@opencode/ai/providers/venice"),
];

fn package(npm: &str) -> Option<&'static str> {
    PACKAGES.iter().find(|(k, _)| *k == npm).map(|(_, v)| *v)
}

/// `protocols(name)`: openai-compatible → chat, anthropic → messages, openai → responses.
fn protocols(name: &'static str) -> Vec<(&'static str, String)> {
    vec![
        (
            "@ai-sdk/openai-compatible",
            format!("@opencode/ai/providers/{name}/chat"),
        ),
        (
            "@ai-sdk/anthropic",
            format!("@opencode/ai/providers/{name}/messages"),
        ),
        (
            "@ai-sdk/openai",
            format!("@opencode/ai/providers/{name}/responses"),
        ),
    ]
}

fn single(npm: &'static str, target: &str) -> Vec<(&'static str, String)> {
    vec![(npm, target.to_string())]
}

/// Per-provider host table (`HOSTS`).
pub fn host_table(provider_id: &str) -> Option<Vec<(&'static str, String)>> {
    Some(match provider_id {
        "alibaba"
        | "alibaba-cn"
        | "alibaba-coding-plan"
        | "alibaba-coding-plan-cn"
        | "alibaba-token-plan"
        | "alibaba-token-plan-cn" => protocols("alibaba"),
        "baseten" => single(
            "@ai-sdk/openai-compatible",
            "@opencode/ai/providers/baseten",
        ),
        "cloudflare-ai-gateway" => vec![
            (
                "@ai-sdk/anthropic",
                "@opencode/ai/providers/cloudflare-ai-gateway".into(),
            ),
            (
                "@ai-sdk/openai",
                "@opencode/ai/providers/cloudflare-ai-gateway".into(),
            ),
            (
                "@ai-sdk/openai-compatible",
                "@opencode/ai/providers/cloudflare-ai-gateway".into(),
            ),
            (
                "ai-gateway-provider",
                "@opencode/ai/providers/cloudflare-ai-gateway".into(),
            ),
        ],
        "cohere" => single(
            "@ai-sdk/openai-compatible",
            "@opencode/ai/providers/cohere/chat",
        ),
        "cloudflare-workers-ai" => single(
            "@ai-sdk/openai-compatible",
            "@opencode/ai/providers/cloudflare-workers-ai",
        ),
        "deepseek" => single(
            "@ai-sdk/openai-compatible",
            "@opencode/ai/providers/deepseek",
        ),
        "digitalocean" => single(
            "@ai-sdk/openai-compatible",
            "@opencode/ai/providers/digitalocean",
        ),
        "fireworks-ai" => single(
            "@ai-sdk/openai-compatible",
            "@opencode/ai/providers/fireworks",
        ),
        "google-vertex" => vec![
            (
                "@ai-sdk/openai-compatible",
                "@opencode/ai/providers/google-vertex/chat".into(),
            ),
            (
                "@ai-sdk/mistral",
                "@opencode/ai/providers/google-vertex/mistral".into(),
            ),
        ],
        "kimi-for-coding" => protocols("moonshot"),
        "meta" => protocols("meta"),
        "minimax" | "minimax-cn" | "minimax-coding-plan" | "minimax-cn-coding-plan" => {
            protocols("minimax")
        }
        "moonshotai" | "moonshotai-cn" => protocols("moonshot"),
        "zai" | "zhipuai" => single(
            "@ai-sdk/openai-compatible",
            "@opencode/ai/providers/zai/chat",
        ),
        "zai-coding-plan" | "zhipuai-coding-plan" => protocols("zai-coding-plan"),
        _ => return None,
    })
}

fn host(provider_id: &str, npm: &str) -> Option<String> {
    host_table(provider_id)?
        .into_iter()
        .find(|(k, _)| *k == npm)
        .map(|(_, v)| v)
}

/// Mapping context (`Context`).
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeContext<'a> {
    pub provider_id: &'a str,
    pub canonical: Option<&'a str>,
    pub model_id: Option<&'a str>,
    /// models.dev `provider.shape`: `"responses" | "completions"`.
    pub shape: Option<&'a str>,
    pub settings: Option<&'a Object>,
}

/// `AISDKNative.native(npm, context)`: host table, Bedrock Mantle, Azure chat, then the package table.
pub fn native(npm: &str, context: &NativeContext<'_>) -> Option<String> {
    if let Some(found) = host(context.provider_id, npm) {
        return Some(found);
    }
    if npm == "@ai-sdk/amazon-bedrock/mantle" {
        return Some(mantle(context.model_id));
    }
    if npm == "@ai-sdk/azure" && azure_chat(context) {
        return Some("@opencode/ai/providers/azure/chat".into());
    }
    package(npm).map(String::from)
}

fn azure_chat(context: &NativeContext<'_>) -> bool {
    context.shape == Some("completions")
        || context.settings.and_then(|s| s.get("useCompletionUrls")) == Some(&Value::Bool(true))
}

/// Mantle serves Claude only through Anthropic Messages and GPT-OSS only through Chat.
fn mantle(model_id: Option<&str>) -> String {
    match model_id {
        None => "@opencode/ai/providers/amazon-bedrock/mantle".into(),
        Some(id) if id.contains("anthropic.") => {
            "@opencode/ai/providers/amazon-bedrock/mantle/messages".into()
        }
        Some(id) => format!(
            "@opencode/ai/providers/amazon-bedrock/mantle/{}",
            if id.contains("gpt-oss") {
                "chat"
            } else {
                "responses"
            }
        ),
    }
}

/// Old hyphenated Vertex entrypoints that stale configs may still name (`LEGACY_VERTEX`).
pub const LEGACY_VERTEX: &[(&str, &str)] = &[
    (
        "@opencode/ai/providers/google-vertex-chat",
        "@opencode/ai/providers/google-vertex/chat",
    ),
    (
        "@opencode/ai/providers/google-vertex-responses",
        "@opencode/ai/providers/google-vertex/responses",
    ),
    (
        "@opencode/ai/providers/google-vertex-interactions",
        "@opencode/ai/providers/google-vertex/interactions",
    ),
    (
        "@opencode/ai/providers/google-vertex-mistral",
        "@opencode/ai/providers/google-vertex/mistral",
    ),
];

/// `resolve(specifier, context)`: the native entrypoint for a stored package specifier, if any.
pub fn resolve(specifier: &str, context: &NativeContext<'_>) -> Option<String> {
    let npm = package_name(specifier);
    if is_aisdk(Some(specifier))
        || package(&npm).is_some()
        || host(context.provider_id, &npm).is_some()
    {
        return native(&npm, context);
    }
    if npm == "@opencode/ai/providers/amazon-bedrock/mantle"
        || npm == "@opencode/ai/providers/amazon-bedrock-mantle"
    {
        return Some(mantle(context.model_id));
    }
    if let Some((_, nested)) = LEGACY_VERTEX.iter().find(|(legacy, _)| *legacy == npm) {
        return Some(nested.to_string());
    }
    if (npm == "@opencode/ai/providers/azure" || npm == "@opencode/ai/providers/azure/responses")
        && azure_chat(context)
    {
        return Some("@opencode/ai/providers/azure/chat".into());
    }
    if BUILTIN_PACKAGES.contains(&npm.as_str()) {
        Some(npm)
    } else {
        None
    }
}

mod rewrite;

pub use rewrite::{Translated, options, rewrite, rewrite_model, rewrite_provider};
