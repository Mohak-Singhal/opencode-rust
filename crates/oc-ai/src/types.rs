//! Normalized request / message / content model (`packages/ai/src/schema/{messages,options}.ts`).

use crate::json::Object;
use crate::media::MediaAsset;
use crate::route::LanguageModel;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

mod content;
mod events;
mod options;
mod tools;

pub use content::{
    CompactionPart, ContentPart, EffortPart, MediaPart, Message, ReasoningPart, Role, SystemPart,
    TextPart, ToolCallPart, ToolChanges, ToolContent, ToolOutput, ToolResultPart, ToolResultValue,
};
pub use events::{FinishReasonDetails, LLMEvent, Usage};
pub use oc_schema::types::FinishReason;
pub use oc_schema::types::{Freeform, FreeformFormat};
pub use oc_util::http::ClientTls;
pub use options::{
    CacheHint, CacheHintType, CacheMessages, CachePolicy, CachePolicyObject, Compatibility,
    DEFAULT_CHUNK_TIMEOUT_MS, DEFAULT_HTTP_TIMEOUT_MS, GenerationOptions, HttpOptions, HttpTimeout,
    ModelDefaults, RequestEncoding, is_cache_ttl,
};
pub use tools::{ToolChoice, ToolChoiceType, ToolDefinition, ToolEntry, ToolNamespace};

/// `ProviderMetadata = Record<string, Record<string, unknown>>`, keyed by metadata namespace.
pub type ProviderMetadata = Object;
/// Flat provider options record interpreted by the selected protocol.
pub type ProviderOptions = Object;

/// Reasoning effort values (open string).
pub const REASONING_EFFORTS: &[&str] =
    &["none", "minimal", "low", "medium", "high", "xhigh", "max"];

// ---------------------------------------------------------------------------------------------
// Request
// ---------------------------------------------------------------------------------------------

/// `LLMRequest`.
#[derive(Debug, Clone)]
pub struct LLMRequest {
    pub id: Option<String>,
    pub model: LanguageModel,
    pub system: Vec<SystemPart>,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolEntry>,
    pub tool_choice: Option<ToolChoice>,
    pub generation: Option<GenerationOptions>,
    pub provider_options: Option<ProviderOptions>,
    pub http: Option<HttpOptions>,
    pub cache: Option<CachePolicy>,
    pub prompt_cache_key: Option<String>,
    pub metadata: Option<Object>,
}

impl LLMRequest {
    pub fn new(model: LanguageModel) -> Self {
        Self {
            id: None,
            model,
            system: vec![],
            messages: vec![],
            tools: vec![],
            tool_choice: None,
            generation: None,
            provider_options: None,
            http: None,
            cache: None,
            prompt_cache_key: None,
            metadata: None,
        }
    }
    pub fn system(mut self, text: impl Into<String>) -> Self {
        self.system.push(SystemPart::text(text));
        self
    }
    pub fn message(mut self, message: Message) -> Self {
        self.messages.push(message);
        self
    }
    pub fn prompt(self, text: impl Into<String>) -> Self {
        self.message(Message::user_text(text))
    }
    pub fn tool(mut self, tool: ToolDefinition) -> Self {
        self.tools.push(ToolEntry::Tool(Box::new(tool)));
        self
    }
    pub fn generation(mut self, generation: GenerationOptions) -> Self {
        self.generation = Some(generation);
        self
    }
    pub fn provider_option(mut self, key: &str, value: Value) -> Self {
        self.provider_options
            .get_or_insert_with(Object::new)
            .insert(key.into(), value);
        self
    }

    /// Generation options or the empty default.
    pub fn generation_options(&self) -> GenerationOptions {
        self.generation.clone().unwrap_or_default()
    }
    /// Provider option lookup (null treated as absent).
    pub fn po(&self, key: &str) -> Option<&Value> {
        self.provider_options
            .as_ref()
            .and_then(|po| po.get(key))
            .filter(|v| !v.is_null())
    }
    pub fn po_str(&self, key: &str) -> Option<&str> {
        self.po(key).and_then(Value::as_str)
    }
    pub fn po_bool(&self, key: &str) -> Option<bool> {
        self.po(key).and_then(Value::as_bool)
    }
    pub fn compat(&self) -> Compatibility {
        self.model.compatibility.clone().unwrap_or_default()
    }
    /// `route.providerMetadataKey ?? provider`.
    pub fn metadata_key(&self) -> String {
        self.model
            .route
            .provider_metadata_key
            .clone()
            .unwrap_or_else(|| self.model.provider.clone())
    }
    pub fn base_url(&self) -> String {
        self.model
            .route
            .endpoint
            .base_url
            .clone()
            .unwrap_or_default()
    }
    pub fn route_id(&self) -> &str {
        &self.model.route.id
    }
}
