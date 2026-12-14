//! Package-name helpers and the built-in and catalog package registries.

// ---------------------------------------------------------------------------------------------
// Packages
// ---------------------------------------------------------------------------------------------

/// `Provider.AISDK_PREFIX`.
pub const AISDK_PREFIX: &str = "aisdk:";

/// `Provider.isAISDK`.
pub fn is_aisdk(value: Option<&str>) -> bool {
    value.map(|v| v.starts_with(AISDK_PREFIX)).unwrap_or(false)
}

/// `Provider.aisdk`: prefix an npm package name with `aisdk:` (idempotent).
pub fn aisdk(value: &str) -> String {
    if value.starts_with(AISDK_PREFIX) {
        value.to_string()
    } else {
        format!("{AISDK_PREFIX}{value}")
    }
}

/// `Provider.packageName`: strip `aisdk:`, migrate the legacy `@opencode-ai/ai/` scope.
pub fn package_name(value: &str) -> String {
    if value.starts_with("@opencode-ai/ai/") {
        return value.replacen("@opencode-ai/", "@opencode/", 1);
    }
    if !value.starts_with(AISDK_PREFIX) {
        return value.to_string();
    }
    value[AISDK_PREFIX.len()..].to_string()
}

/// Native `@opencode/ai/providers/*` entrypoints bundled with Core and loadable by name from config
/// (`packages/core/src/provider.ts` `builtinPackages`) as chat packages; the image and decision entrypoints are
/// in [`CATALOG_PACKAGES`] and load through [`crate::catalog::resolve::from_catalog_media`]. The legacy hyphenated Vertex names and `amazon-bedrock-mantle` are not listed:
/// [`super::native::resolve`] rewrites them to the nested entrypoints, though the loader still accepts
/// them.
pub const BUILTIN_PACKAGES: &[&str] = &[
    "@opencode/ai/providers/alibaba",
    "@opencode/ai/providers/alibaba/chat",
    "@opencode/ai/providers/alibaba/messages",
    "@opencode/ai/providers/alibaba/responses",
    "@opencode/ai/providers/amazon-bedrock",
    "@opencode/ai/providers/amazon-bedrock/mantle",
    "@opencode/ai/providers/amazon-bedrock/mantle/chat",
    "@opencode/ai/providers/amazon-bedrock/mantle/messages",
    "@opencode/ai/providers/amazon-bedrock/mantle/responses",
    "@opencode/ai/providers/anthropic",
    "@opencode/ai/providers/anthropic-compatible",
    "@opencode/ai/providers/azure",
    "@opencode/ai/providers/azure/chat",
    "@opencode/ai/providers/azure/messages",
    "@opencode/ai/providers/azure/responses",
    "@opencode/ai/providers/baseten",
    "@opencode/ai/providers/cerebras",
    "@opencode/ai/providers/cloudflare-ai-gateway",
    "@opencode/ai/providers/cloudflare-workers-ai",
    "@opencode/ai/providers/cohere",
    "@opencode/ai/providers/cohere/chat",
    "@opencode/ai/providers/deepinfra",
    "@opencode/ai/providers/deepseek",
    "@opencode/ai/providers/digitalocean",
    "@opencode/ai/providers/digitalocean/responses",
    "@opencode/ai/providers/fireworks",
    "@opencode/ai/providers/google",
    "@opencode/ai/providers/google/interactions",
    "@opencode/ai/providers/google-vertex",
    "@opencode/ai/providers/google-vertex/chat",
    "@opencode/ai/providers/google-vertex/gemini",
    "@opencode/ai/providers/google-vertex/interactions",
    "@opencode/ai/providers/google-vertex/messages",
    "@opencode/ai/providers/google-vertex/mistral",
    "@opencode/ai/providers/google-vertex/responses",
    "@opencode/ai/providers/google-vertex-messages",
    "@opencode/ai/providers/groq",
    "@opencode/ai/providers/meta",
    "@opencode/ai/providers/meta/chat",
    "@opencode/ai/providers/meta/messages",
    "@opencode/ai/providers/meta/responses",
    "@opencode/ai/providers/minimax",
    "@opencode/ai/providers/minimax/chat",
    "@opencode/ai/providers/minimax/messages",
    "@opencode/ai/providers/minimax/responses",
    "@opencode/ai/providers/mistral",
    "@opencode/ai/providers/moonshot",
    "@opencode/ai/providers/moonshot/chat",
    "@opencode/ai/providers/moonshot/messages",
    "@opencode/ai/providers/moonshot/responses",
    "@opencode/ai/providers/openai",
    "@opencode/ai/providers/openai/chat",
    "@opencode/ai/providers/openai/responses",
    "@opencode/ai/providers/openai-compatible",
    "@opencode/ai/providers/openai-compatible/responses",
    "@opencode/ai/providers/openai-compatible-responses",
    "@opencode/ai/providers/openrouter",
    "@opencode/ai/providers/openrouter/responses",
    "@opencode/ai/providers/togetherai",
    "@opencode/ai/providers/venice",
    "@opencode/ai/providers/venice/responses",
    "@opencode/ai/providers/vercel-ai-gateway",
    "@opencode/ai/providers/vercel-ai-gateway/chat",
    "@opencode/ai/providers/vercel-ai-gateway/messages",
    "@opencode/ai/providers/vercel-ai-gateway/responses",
    "@opencode/ai/providers/xai",
    "@opencode/ai/providers/zai",
    "@opencode/ai/providers/zai/chat",
    "@opencode/ai/providers/zai-coding-plan",
    "@opencode/ai/providers/zai-coding-plan/chat",
    "@opencode/ai/providers/zai-coding-plan/messages",
    "@opencode/ai/providers/zai-coding-plan/responses",
];

/// Every `@opencode/ai/providers/*` entrypoint upstream's Core bundles (`Provider.builtinPackages`),
/// including the image, decision and video entrypoints (2.3.1 keeps video models in the catalog; opencode-rs lists them but
/// does not generate videos). The models.dev catalog keeps
/// models whose API names one of these (`loadable`); a chat model whose package is missing from
/// [`BUILTIN_PACKAGES`] fails to load.
pub const CATALOG_PACKAGES: &[&str] = &[
    "@opencode/ai/providers/alibaba",
    "@opencode/ai/providers/alibaba/chat",
    "@opencode/ai/providers/alibaba/messages",
    "@opencode/ai/providers/alibaba/responses",
    "@opencode/ai/providers/alibaba/images",
    "@opencode/ai/providers/amazon-bedrock",
    "@opencode/ai/providers/amazon-bedrock/mantle",
    "@opencode/ai/providers/amazon-bedrock/mantle/chat",
    "@opencode/ai/providers/amazon-bedrock/mantle/messages",
    "@opencode/ai/providers/amazon-bedrock/mantle/responses",
    "@opencode/ai/providers/anthropic",
    "@opencode/ai/providers/anthropic-compatible",
    "@opencode/ai/providers/azure",
    "@opencode/ai/providers/azure/chat",
    "@opencode/ai/providers/azure/responses",
    "@opencode/ai/providers/azure/images",
    "@opencode/ai/providers/azure/messages",
    "@opencode/ai/providers/baseten",
    "@opencode/ai/providers/baseten/decisions",
    "@opencode/ai/providers/byteplus/videos",
    "@opencode/ai/providers/cerebras",
    "@opencode/ai/providers/cloudflare-ai-gateway",
    "@opencode/ai/providers/cloudflare-ai-gateway/decisions",
    "@opencode/ai/providers/cloudflare-workers-ai",
    "@opencode/ai/providers/cloudflare-workers-ai/decisions",
    "@opencode/ai/providers/cloudflare-workers-ai/images",
    "@opencode/ai/providers/cohere",
    "@opencode/ai/providers/cohere/chat",
    "@opencode/ai/providers/deepinfra",
    "@opencode/ai/providers/deepseek",
    "@opencode/ai/providers/digitalocean",
    "@opencode/ai/providers/digitalocean/decisions",
    "@opencode/ai/providers/digitalocean/images",
    "@opencode/ai/providers/digitalocean/responses",
    "@opencode/ai/providers/fireworks",
    "@opencode/ai/providers/google",
    "@opencode/ai/providers/google/decisions",
    "@opencode/ai/providers/google/interactions",
    "@opencode/ai/providers/google/images",
    "@opencode/ai/providers/google/videos",
    "@opencode/ai/providers/google-vertex",
    "@opencode/ai/providers/google-vertex/chat",
    "@opencode/ai/providers/google-vertex/gemini",
    "@opencode/ai/providers/google-vertex/interactions",
    "@opencode/ai/providers/google-vertex/messages",
    "@opencode/ai/providers/google-vertex/mistral",
    "@opencode/ai/providers/google-vertex/responses",
    "@opencode/ai/providers/google-vertex/images",
    "@opencode/ai/providers/google-vertex-messages",
    "@opencode/ai/providers/groq",
    "@opencode/ai/providers/meta",
    "@opencode/ai/providers/meta/chat",
    "@opencode/ai/providers/meta/images",
    "@opencode/ai/providers/meta/messages",
    "@opencode/ai/providers/meta/responses",
    "@opencode/ai/providers/minimax",
    "@opencode/ai/providers/minimax/chat",
    "@opencode/ai/providers/minimax/images",
    "@opencode/ai/providers/minimax/messages",
    "@opencode/ai/providers/minimax/responses",
    "@opencode/ai/providers/minimax/videos",
    "@opencode/ai/providers/mistral",
    "@opencode/ai/providers/moonshot",
    "@opencode/ai/providers/moonshot/chat",
    "@opencode/ai/providers/moonshot/messages",
    "@opencode/ai/providers/moonshot/responses",
    "@opencode/ai/providers/openai",
    "@opencode/ai/providers/openai/chat",
    "@opencode/ai/providers/openai/responses",
    "@opencode/ai/providers/openai/images",
    "@opencode/ai/providers/openai-compatible",
    "@opencode/ai/providers/openai-compatible/responses",
    "@opencode/ai/providers/openai-compatible/images",
    "@opencode/ai/providers/openai-compatible/decisions",
    "@opencode/ai/providers/openai-compatible-responses",
    "@opencode/ai/providers/opencode/decisions",
    "@opencode/ai/providers/openrouter",
    "@opencode/ai/providers/openrouter/decisions",
    "@opencode/ai/providers/openrouter/images",
    "@opencode/ai/providers/openrouter/responses",
    "@opencode/ai/providers/openrouter/videos",
    "@opencode/ai/providers/togetherai",
    "@opencode/ai/providers/typesafe-ai/decisions",
    "@opencode/ai/providers/venice",
    "@opencode/ai/providers/venice/responses",
    "@opencode/ai/providers/volcengine/videos",
    "@opencode/ai/providers/vercel-ai-gateway",
    "@opencode/ai/providers/vercel-ai-gateway/chat",
    "@opencode/ai/providers/vercel-ai-gateway/messages",
    "@opencode/ai/providers/vercel-ai-gateway/responses",
    "@opencode/ai/providers/vercel-ai-gateway/decisions",
    "@opencode/ai/providers/vercel-ai-gateway/images",
    "@opencode/ai/providers/xai",
    "@opencode/ai/providers/xai/images",
    "@opencode/ai/providers/xai/videos",
    "@opencode/ai/providers/zai",
    "@opencode/ai/providers/zai/chat",
    "@opencode/ai/providers/zai/images",
    "@opencode/ai/providers/zai-coding-plan",
    "@opencode/ai/providers/zai-coding-plan/chat",
    "@opencode/ai/providers/zai-coding-plan/messages",
    "@opencode/ai/providers/zai-coding-plan/responses",
    "@opencode/ai/protocols/deepgram-transcription",
    "@opencode/ai/protocols/google-transcription",
    "@opencode/ai/protocols/openai-transcription",
    "@opencode/ai/providers/alibaba/embeddings",
    "@opencode/ai/providers/azure/embeddings",
    "@opencode/ai/providers/cohere/embeddings",
    "@opencode/ai/providers/deepinfra/embeddings",
    "@opencode/ai/providers/digitalocean/embeddings",
    "@opencode/ai/providers/elevenlabs",
    "@opencode/ai/providers/fireworks/embeddings",
    "@opencode/ai/providers/google-vertex/embeddings",
    "@opencode/ai/providers/google/embeddings",
    "@opencode/ai/providers/openai-compatible/embeddings",
    "@opencode/ai/providers/openai/embeddings",
    "@opencode/ai/providers/openrouter/embeddings",
    "@opencode/ai/providers/vercel-ai-gateway/embeddings",
];
