//! Session context usage (`core/src/session/context-usage.ts`): per-step provider-delta
//! occupancy buckets for a session's active epoch (`get`) and a wire-ordered raw index
//! of the same epoch (`raw`), behind the `experimental.session.contextUsage` /
//! `experimental.session.contextRaw` operations.
//!
//! Messages are projected from the stored JSON rows (parts folded in, media refs kept
//! and described from the blob table, exactly like upstream's
//! `decodeMessageRowsWithRefs`), and the wire shapes mirror
//! `session/runner/to-llm-message.ts`.

use std::collections::{HashMap, HashSet};

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use oc_schema::types::ModelRef;
use oc_storage::Database;

pub use crate::context_usage_classify::{
    BucketID, GlobalPaths, bucket_for_source, classify_synthetic, classify_tool_call,
    estimate_tokens, is_global_agents_path, js_len, prompt_chars_per_token, route_system_update,
};

mod attribution;
mod loading;
mod wire;

use attribution::*;
pub use loading::{get, raw};
use wire::*;

#[derive(Debug)]
pub enum Error {
    /// `SessionErrors.NotFoundError`.
    NotFound(String),
    /// `SessionErrors.MessageDecodeError`.
    MessageDecode(String),
    Other(anyhow::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotFound(id) => write!(f, "Session not found: {id}"),
            Error::MessageDecode(id) => write!(f, "Failed to decode session message {id}"),
            Error::Other(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        Error::Other(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

// ---------------------------------------------------------------------------------------------
// Output schema (`schema/src/session-context-usage.ts`)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemRefKind {
    System,
    Tools,
    Instruction,
    Message,
    Part,
    Compaction,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ItemRef {
    pub kind: ItemRefKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(rename = "messageID", default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(rename = "partID", default, skip_serializing_if = "Option::is_none")]
    pub part_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(rename = "toolName", default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
}

impl ItemRef {
    fn new(kind: ItemRefKind) -> Self {
        Self {
            kind,
            source: None,
            message_id: None,
            part_id: None,
            index: None,
            name: None,
            tool_name: None,
        }
    }
    fn system(source: &str) -> Self {
        Self {
            source: Some(source.to_string()),
            ..Self::new(ItemRefKind::System)
        }
    }
    fn instruction(source: &str, name: Option<String>) -> Self {
        Self {
            source: Some(source.to_string()),
            name,
            ..Self::new(ItemRefKind::Instruction)
        }
    }
    fn message(
        message_id: &str,
        index: Option<i64>,
        name: Option<String>,
        source: Option<String>,
    ) -> Self {
        Self {
            message_id: Some(message_id.to_string()),
            index,
            name,
            source,
            ..Self::new(ItemRefKind::Message)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PromptPart {
    pub label: String,
    pub source: String,
    pub chars: i64,
    pub tokens: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptSource {
    Live,
    Estimated,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Prompt {
    pub source: PromptSource,
    pub system: Vec<PromptPart>,
    pub tools: Vec<PromptPart>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub measured: i64,
    pub limit: i64,
    #[serde(
        rename = "compactionTrigger",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub compaction_trigger: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserve: Option<i64>,
    #[serde(rename = "lastOutput")]
    pub last_output: i64,
    #[serde(rename = "lastReasoning")]
    pub last_reasoning: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct CacheTokens {
    pub input: i64,
    #[serde(rename = "cacheRead")]
    pub cache_read: i64,
    #[serde(rename = "cacheWrite")]
    pub cache_write: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cache {
    pub last: CacheTokens,
    pub session: CacheTokens,
    pub misses: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaDim {
    pub width: i64,
    pub height: i64,
    pub mime: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Media {
    pub count: i64,
    pub bytes: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dims: Option<Vec<MediaDim>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BucketItem {
    pub id: String,
    pub label: String,
    pub tokens: i64,
    pub chars: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r#ref: Option<ItemRef>,
    #[serde(rename = "inTok", default, skip_serializing_if = "Option::is_none")]
    pub in_tok: Option<i64>,
    #[serde(rename = "outTok", default, skip_serializing_if = "Option::is_none")]
    pub out_tok: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Bucket {
    pub id: BucketID,
    pub tokens: i64,
    pub count: i64,
    pub items: Vec<BucketItem>,
    #[serde(rename = "inTok", default, skip_serializing_if = "Option::is_none")]
    pub in_tok: Option<i64>,
    #[serde(rename = "outTok", default, skip_serializing_if = "Option::is_none")]
    pub out_tok: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub seq: i64,
    #[serde(rename = "messageID")]
    pub message_id: String,
    pub prompt: i64,
    pub input: i64,
    pub output: i64,
    pub reasoning: i64,
    #[serde(rename = "cacheRead")]
    pub cache_read: i64,
    #[serde(rename = "cacheWrite")]
    pub cache_write: i64,
    pub delta: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<BucketID>,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Info {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "throughSeq")]
    pub through_seq: i64,
    pub compacted: bool,
    #[serde(rename = "compactionCount")]
    pub compaction_count: i64,
    #[serde(rename = "estimatedTotal")]
    pub estimated_total: i64,
    pub window: Window,
    pub cache: Cache,
    pub media: Media,
    pub prompt: Prompt,
    pub buckets: Vec<Bucket>,
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RawSlot {
    System,
    Tools,
    #[default]
    Messages,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RawRole {
    System,
    Tools,
    #[default]
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RawPart {
    pub index: i64,
    pub slot: RawSlot,
    pub wire: String,
    pub role: RawRole,
    pub category: BucketID,
    pub title: String,
    pub chars: i64,
    pub tokens: i64,
    #[serde(rename = "offsetTokens")]
    pub offset_tokens: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r#ref: Option<ItemRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RawInfo {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "throughSeq")]
    pub through_seq: i64,
    pub source: PromptSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
    #[serde(rename = "measuredPrompt")]
    pub measured_prompt: i64,
    pub parts: Vec<RawPart>,
}

// ---------------------------------------------------------------------------------------------
// Inputs

#[derive(Debug, Clone)]
pub struct LiveTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// The live selection (`SessionContext.select`): the agent, its rendered instructions and
/// tool definitions, as the mounted location would send them.
#[derive(Debug, Clone)]
pub struct LivePrompt {
    pub agent_id: String,
    pub agent_system: Option<String>,
    /// `Instructions.renderInitial` parts `(key, text)`.
    pub rendered: Vec<(String, String)>,
    pub tools: Vec<LiveTool>,
}

/// The catalog facts context usage reads (`Model.Service.get`).
#[derive(Debug, Clone)]
pub struct ModelLite {
    pub name: String,
    pub limit_context: i64,
    pub limit_input: Option<i64>,
}

pub type CatalogLookup<'a> = &'a dyn Fn(&ModelRef) -> Option<ModelLite>;

pub struct Input {
    pub session_id: String,
    pub top_items: Option<i64>,
    pub include_text: bool,
}

pub struct RawInput {
    pub session_id: String,
    pub include_prompt: bool,
}

// ---------------------------------------------------------------------------------------------
// Small helpers (context-usage.ts top-levels)

#[cfg(test)]
mod tests;
