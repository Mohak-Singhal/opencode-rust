//! OpenAI Chat Completions protocol (`protocols/openai-chat.ts`, `openai-compatible-chat.ts`).

use super::lifecycle::Lifecycle;
use super::openai_freeform::{self as freeform, Custom};
use super::options;
use super::shared::{
    self, CacheControl, ToolChoiceMode, flatten_tool_request, match_tool_choice, prompt_cache_key,
    tool_file_media, tool_result_text, unsupported_content, wrapped_system_update,
};
use super::tool_stream::{StreamKey, ToolStream};
use super::{Protocol, Step, StreamParser, decode_json_frame, route_label};
use crate::error::{AIError, ProviderFailure, classify_provider_failure};
use crate::json::{Object, encode, num};
use crate::route::framing::{Frame, Framing};
use crate::route::{Endpoint, Route};
use crate::types::*;
use indexmap::{IndexMap, IndexSet};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

mod body;
mod lower;
mod stream;

pub use body::body_fields;
use lower::*;
pub use stream::{ChatParser, ChatStreamHooks, map_usage, map_usage_in};

pub const ADAPTER: &str = "openai-chat";
const NAME: &str = "OpenAI Chat";
pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
pub const PATH: &str = "/chat/completions";
const RESERVED_REASONING_FIELDS: &[&str] = &["role", "content", "refusal", "tool_calls"];

/// Ordered body fields; `None` = undefined.
pub type Fields = IndexMap<String, Option<Value>>;

pub fn finalize(fields: Fields) -> Value {
    Value::Object(
        fields
            .into_iter()
            .filter_map(|(k, v)| v.map(|v| (k, v)))
            .collect(),
    )
}

pub type AssistantHook = Arc<dyn Fn(&Message, &mut Object) + Send + Sync>;

/// Lowering options for wrappers.
#[derive(Clone, Default)]
pub struct ChatOptions {
    /// Lower cache hints to `cache_control` (DigitalOcean, OpenRouter, Alibaba, Venice).
    pub cache_control: bool,
    /// Project provider-specific fields onto lowered assistant messages.
    pub assistant: Option<AssistantHook>,
}

// ---------------------------------------------------------------------------------------------
// Detection
// ---------------------------------------------------------------------------------------------

pub fn detect_max_tokens_field(provider: &str, base_url: &str) -> &'static str {
    let p = provider.to_lowercase();
    let url = base_url.to_lowercase();
    let max_tokens = [
        "deepseek",
        "moonshotai",
        "togetherai",
        "zai",
        "zai-coding-plan",
        "zhipuai",
        "zhipuai-coding-plan",
        "nvidia",
        "cerebras",
        "chutes",
        "cloudflare-ai-gateway",
        "cloudflare-workers-ai",
    ]
    .contains(&p.as_str())
        || [
            "deepseek.com",
            "api.moonshot.ai",
            "api.together.",
            "api.z.ai",
            "open.bigmodel.cn",
            "integrate.api.nvidia.com",
            "cerebras.ai",
            "llm.chutes.ai",
            "gateway.ai.cloudflare.com",
            "api.cloudflare.com",
        ]
        .iter()
        .any(|s| url.contains(s));
    if max_tokens {
        "max_tokens"
    } else {
        "max_completion_tokens"
    }
}

/// `store` defaults to false on OpenAI and Azure, but org-level logging can still store requests that
/// omit it, so send an explicit `store: false` there. Strict OpenAI-style APIs reject the field with a
/// 400, so omit it everywhere else.
pub fn detect_supports_store(provider: &str, base_url: &str) -> bool {
    let p = provider.to_lowercase();
    let url = base_url.to_lowercase();
    p == "openai"
        || p == "azure"
        || url.contains("api.openai.com")
        || url.contains(".openai.azure.com")
        || url.contains(".cognitiveservices.azure.com")
        || url.contains(".services.ai.azure.com")
}

pub fn detect_supports_strict_mode(provider: &str, base_url: &str) -> bool {
    let p = provider.to_lowercase();
    let url = base_url.to_lowercase();
    let moonshot = p == "moonshotai" || p == "moonshotai-cn" || url.contains("api.moonshot.");
    let together = p == "togetherai" || p == "together" || url.contains("api.together.");
    let cf = p == "cloudflare-ai-gateway" || url.contains("gateway.ai.cloudflare.com");
    let nvidia = p == "nvidia" || url.contains("integrate.api.nvidia.com");
    !moonshot && !together && !cf && !nvidia
}

pub fn detect_zai_tool_stream(provider: &str, base_url: &str, model_id: &str) -> bool {
    let p = provider.to_lowercase();
    let url = base_url.to_lowercase();
    let zai = ["zai", "zai-coding-plan", "zhipuai", "zhipuai-coding-plan"].contains(&p.as_str())
        || url.contains("api.z.ai")
        || url.contains("open.bigmodel.cn");
    if !zai {
        return false;
    }
    !matches!(
        model_id.to_lowercase().as_str(),
        "glm-4.5" | "glm-4.5-air" | "glm-4.5-flash" | "glm-4.5v"
    )
}

// ---------------------------------------------------------------------------------------------
// Protocol + routes
// ---------------------------------------------------------------------------------------------

pub struct OpenAIChat {
    pub options: ChatOptions,
}

impl Protocol for OpenAIChat {
    fn id(&self) -> &str {
        ADAPTER
    }
    fn body(&self, request: &LLMRequest) -> Result<Value, AIError> {
        Ok(finalize(body_fields(request, &self.options)?))
    }
    fn parser(&self, request: &LLMRequest) -> Box<dyn StreamParser> {
        Box::new(ChatParser::new(request))
    }
}

pub fn protocol() -> Arc<dyn Protocol> {
    Arc::new(OpenAIChat {
        options: ChatOptions::default(),
    })
}

pub fn protocol_with(options: ChatOptions) -> Arc<dyn Protocol> {
    Arc::new(OpenAIChat { options })
}

/// `openai-chat` route.
pub fn route() -> Route {
    Route::new(
        ADAPTER,
        protocol(),
        Endpoint::new(Some(DEFAULT_BASE_URL), PATH),
        Framing::SseWithDone,
    )
    .initial_provider("openai", Some("openai"))
}

/// `openai-compatible-chat` route (no provider, no default baseURL; metadata key `openai`, re-keyed when a
/// provider is set via [`Route::provider`]).
pub fn compatible_route() -> Route {
    Route::new(
        "openai-compatible-chat",
        protocol(),
        Endpoint::new(None, PATH),
        Framing::SseWithDone,
    )
    .metadata_key("openai")
}
