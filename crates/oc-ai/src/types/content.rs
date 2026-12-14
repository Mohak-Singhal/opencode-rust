//! Message content: system, text, media, tool, reasoning, compaction and effort parts, and [`Message`].

use super::ProviderMetadata;
use super::options::CacheHint;
use super::tools::ToolEntry;
use crate::json::Object;
use crate::media::MediaAsset;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `Tool.Content`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ToolContent {
    Text {
        text: String,
    },
    File {
        uri: String,
        mime: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
}

/// `ToolResultValue`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "lowercase")]
pub enum ToolResultValue {
    Json(Value),
    Text(Value),
    Error(Value),
    Content(Vec<ToolContent>),
}

impl ToolResultValue {
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Json(_) => "json",
            Self::Text(_) => "text",
            Self::Error(_) => "error",
            Self::Content(_) => "content",
        }
    }
    pub fn text(value: impl Into<String>) -> Self {
        Self::Text(Value::String(value.into()))
    }
    pub fn error(value: impl Into<String>) -> Self {
        Self::Error(Value::String(value.into()))
    }
}

/// `ToolOutput`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolOutput {
    pub structured: Value,
    pub content: Vec<ToolContent>,
}

impl ToolOutput {
    pub fn from_result_value(result: &ToolResultValue) -> Option<ToolOutput> {
        match result {
            ToolResultValue::Json(v) => Some(ToolOutput {
                structured: v.clone(),
                content: vec![],
            }),
            ToolResultValue::Text(v) => Some(ToolOutput {
                structured: Value::Object(Object::new()),
                content: vec![ToolContent::Text {
                    text: value_text(v),
                }],
            }),
            ToolResultValue::Content(c) => Some(ToolOutput {
                structured: Value::Object(Object::new()),
                content: c.clone(),
            }),
            ToolResultValue::Error(_) => None,
        }
    }
    pub fn to_result_value(&self) -> ToolResultValue {
        if self.content.is_empty() {
            return ToolResultValue::Json(self.structured.clone());
        }
        if self.content.len() == 1
            && let ToolContent::Text { text } = &self.content[0]
        {
            return ToolResultValue::Text(Value::String(text.clone()));
        }
        ToolResultValue::Content(self.content.clone())
    }
}

fn value_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => crate::json::encode(other),
    }
}

/// System prompt part.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemPart {
    #[serde(rename = "type", default = "text_type")]
    pub kind: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Object>,
}

fn text_type() -> String {
    "text".into()
}

impl SystemPart {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            kind: "text".into(),
            text: text.into(),
            cache: None,
            metadata: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextPart {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Object>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<ProviderMetadata>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaPart {
    pub media: Box<MediaAsset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Object>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<ProviderMetadata>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallPart {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(default)]
    pub input: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_executed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Object>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<ProviderMetadata>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolResultPart {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    pub result: ToolResultValue,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_executed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Object>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<ProviderMetadata>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReasoningPart {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encrypted: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Object>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<ProviderMetadata>,
}

/// Provider-generated context checkpoint: exactly one of `encrypted` / `text` (text may be `null`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactionPart {
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encrypted: Option<String>,
    /// `Some(None)` = provider failed to summarize (`text: null`); `None` = absent.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    pub text: Option<Option<String>>,
}

mod double_option {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    pub fn serialize<S: Serializer>(
        value: &Option<Option<String>>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(inner) => inner.serialize(s),
            None => s.serialize_none(),
        }
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<Option<String>>, D::Error> {
        Ok(Some(Option::<String>::deserialize(d)?))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffortPart {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
}

/// `ContentPart`, tagged by `type`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ContentPart {
    Text(TextPart),
    Media(MediaPart),
    ToolCall(ToolCallPart),
    ToolResult(ToolResultPart),
    Reasoning(ReasoningPart),
    Compaction(CompactionPart),
    Effort(EffortPart),
}

impl ContentPart {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text(TextPart {
            text: text.into(),
            cache: None,
            metadata: None,
            provider_metadata: None,
        })
    }
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Text(_) => "text",
            Self::Media(_) => "media",
            Self::ToolCall(_) => "tool-call",
            Self::ToolResult(_) => "tool-result",
            Self::Reasoning(_) => "reasoning",
            Self::Compaction(_) => "compaction",
            Self::Effort(_) => "effort",
        }
    }
    pub fn cache(&self) -> Option<&CacheHint> {
        match self {
            Self::Text(p) => p.cache.as_ref(),
            Self::Media(p) => p.cache.as_ref(),
            Self::ToolCall(p) => p.cache.as_ref(),
            Self::ToolResult(p) => p.cache.as_ref(),
            Self::Reasoning(p) => p.cache.as_ref(),
            Self::Effort(p) => p.cache.as_ref(),
            Self::Compaction(_) => None,
        }
    }
    pub fn set_cache(&mut self, hint: CacheHint) {
        match self {
            Self::Text(p) => p.cache = Some(hint),
            Self::Media(p) => p.cache = Some(hint),
            Self::ToolCall(p) => p.cache = Some(hint),
            Self::ToolResult(p) => p.cache = Some(hint),
            Self::Reasoning(p) => p.cache = Some(hint),
            Self::Effort(p) => p.cache = Some(hint),
            Self::Compaction(_) => {}
        }
    }
    pub fn provider_metadata(&self) -> Option<&ProviderMetadata> {
        match self {
            Self::Text(p) => p.provider_metadata.as_ref(),
            Self::Media(p) => p.provider_metadata.as_ref(),
            Self::ToolCall(p) => p.provider_metadata.as_ref(),
            Self::ToolResult(p) => p.provider_metadata.as_ref(),
            Self::Reasoning(p) => p.provider_metadata.as_ref(),
            _ => None,
        }
    }
    pub fn metadata(&self) -> Option<&Object> {
        match self {
            Self::Text(p) => p.metadata.as_ref(),
            Self::Media(p) => p.metadata.as_ref(),
            Self::ToolCall(p) => p.metadata.as_ref(),
            Self::ToolResult(p) => p.metadata.as_ref(),
            Self::Reasoning(p) => p.metadata.as_ref(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

impl Role {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
        }
    }
}

/// `Message`.
/// Chronological tool additions/redefinitions and removals in a system message.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolChanges {
    pub add: Vec<ToolEntry>,
    pub remove: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub role: Role,
    pub content: Vec<ContentPart>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Object>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<ProviderMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<Object>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<ToolChanges>,
}

impl Message {
    pub fn new(role: Role, content: Vec<ContentPart>) -> Self {
        Self {
            id: None,
            role,
            content,
            metadata: None,
            provider_metadata: None,
            native: None,
            tools: None,
        }
    }
    pub fn user(content: Vec<ContentPart>) -> Self {
        Self::new(Role::User, content)
    }
    pub fn user_text(text: impl Into<String>) -> Self {
        Self::new(Role::User, vec![ContentPart::text(text)])
    }
    pub fn assistant(content: Vec<ContentPart>) -> Self {
        Self::new(Role::Assistant, content)
    }
    /// Chronological system update.
    pub fn system(text: impl Into<String>) -> Self {
        Self::new(Role::System, vec![ContentPart::text(text)])
    }
    pub fn tool_update(add: Vec<ToolEntry>, remove: Vec<String>) -> Self {
        let mut message = Self::new(Role::System, vec![]);
        message.tools = Some(ToolChanges { add, remove });
        message
    }
    pub fn effort(effort: Option<String>, previous: Option<String>) -> Self {
        Self::new(
            Role::System,
            vec![ContentPart::Effort(EffortPart {
                effort,
                previous,
                cache: None,
            })],
        )
    }
    pub fn tool(result: ToolResultPart) -> Self {
        Self::new(Role::Tool, vec![ContentPart::ToolResult(result)])
    }
}
