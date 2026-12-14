//! Mistral Chat protocol (`protocols/mistral-chat.ts`, `utils/mistral-tool-id.ts`).

use super::{Protocol, StreamParser};
use crate::error::AIError;
use crate::route::framing::Framing;
use crate::route::{Endpoint, Route};
use crate::types::LLMRequest;
use serde_json::Value;
use std::sync::Arc;

mod body;
mod lower;
mod stream;

pub use body::body_fields;
pub use stream::MistralParser;

pub const ADAPTER: &str = "mistral-chat";
const NAME: &str = "Mistral Chat";
pub const DEFAULT_BASE_URL: &str = "https://api.mistral.ai/v1";
pub const PATH: &str = "/chat/completions";

pub struct MistralChat;

impl Protocol for MistralChat {
    fn id(&self) -> &str {
        ADAPTER
    }
    fn body(&self, request: &LLMRequest) -> Result<Value, AIError> {
        Ok(Value::Object(
            body_fields(request)?
                .into_iter()
                .filter_map(|(k, v)| v.map(|v| (k, v)))
                .collect(),
        ))
    }
    fn parser(&self, request: &LLMRequest) -> Box<dyn StreamParser> {
        Box::new(MistralParser::new(request))
    }
}

pub fn protocol() -> Arc<dyn Protocol> {
    Arc::new(MistralChat)
}

/// Vertex Mistral: Mistral body without `prompt_cache_key`.
pub struct VertexMistral;

impl Protocol for VertexMistral {
    fn id(&self) -> &str {
        ADAPTER
    }
    fn body(&self, request: &LLMRequest) -> Result<Value, AIError> {
        let mut f = body_fields(request)?;
        f.shift_remove("prompt_cache_key");
        Ok(Value::Object(
            f.into_iter()
                .filter_map(|(k, v)| v.map(|v| (k, v)))
                .collect(),
        ))
    }
    fn parser(&self, request: &LLMRequest) -> Box<dyn StreamParser> {
        Box::new(MistralParser::new(request))
    }
}

pub fn vertex_protocol() -> Arc<dyn Protocol> {
    Arc::new(VertexMistral)
}

pub fn route() -> Route {
    Route::new(
        ADAPTER,
        protocol(),
        Endpoint::new(Some(DEFAULT_BASE_URL), PATH),
        Framing::SseWithDone,
    )
    .initial_provider("mistral", Some("mistral"))
}
