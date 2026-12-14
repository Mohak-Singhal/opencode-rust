//! Bedrock Converse protocol (`protocols/bedrock-converse.ts`, `utils/bedrock-cache.ts`,
//! `utils/bedrock-media.ts`, `utils/bedrock-auth.ts`, `providers/amazon-bedrock.ts`).

pub mod aws;
pub mod sigv4;

use super::{Protocol, StreamParser};
use crate::error::AIError;
use crate::route::framing::Framing;
use crate::route::{Endpoint, Route};
use crate::types::*;
use serde_json::Value;
use std::sync::Arc;

pub use aws::{
    BedrockAuthOptions, CredentialSource, bedrock_auth, bedrock_base_url, resolve_region,
    sigv4_auth,
};
pub use sigv4::AwsCredentials;

mod body;
mod lower;
mod stream;

pub use body::body;
pub use stream::Parser;

pub const ADAPTER: &str = "bedrock-converse";
const NAME: &str = "Bedrock Converse";
const MIN_THINKING_BUDGET: f64 = 1024.0;
const CAP: u32 = 4;

const LEGACY_CLAUDE: &[&str] = &[
    "anthropic.claude-instant",
    "anthropic.claude-v1",
    "anthropic.claude-v2",
    "anthropic.claude-3-",
];
const CLAUDE_5M: &[&str] = &[
    "anthropic.claude-3-5-sonnet-20241022-v2:0",
    "anthropic.claude-3-5-haiku-20241022-v1:0",
    "anthropic.claude-3-7-sonnet-20250219-v1:0",
    "anthropic.claude-sonnet-4-20250514-v1:0",
    "anthropic.claude-opus-4-20250514-v1:0",
    "anthropic.claude-opus-4-1-20250805-v1:0",
];

pub struct BedrockConverse;

impl Protocol for BedrockConverse {
    fn id(&self) -> &str {
        ADAPTER
    }
    fn body(&self, request: &LLMRequest) -> Result<Value, AIError> {
        body(request)
    }
    fn parser(&self, request: &LLMRequest) -> Box<dyn StreamParser> {
        Box::new(Parser::new(request))
    }
}

pub fn protocol() -> Arc<dyn Protocol> {
    Arc::new(BedrockConverse)
}

/// `bedrock-converse` route (baseURL/auth configured by the provider factory).
pub fn route() -> Route {
    Route::new(
        ADAPTER,
        protocol(),
        Endpoint::dynamic(None, |_, body| {
            let model = body.get("modelId").and_then(Value::as_str).unwrap_or("");
            format!(
                "/model/{}/converse-stream",
                sigv4::encode_uri_component(model)
            )
        }),
        Framing::AwsEventStream(ADAPTER.into()),
    )
    .initial_provider("bedrock", Some("bedrock"))
    .auth(sigv4_auth(None, "bedrock", NAME))
}
