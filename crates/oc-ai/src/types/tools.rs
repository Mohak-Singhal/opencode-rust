//! Tool definitions, namespaces and tool choice.

use super::options::CacheHint;
use crate::json::Object;
use oc_schema::types::Freeform;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `ToolDefinition`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Object,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Object>,
    /// Raw-text wire encoding for a tool with exactly one required string parameter (`LLM.Freeform`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freeform: Option<Freeform>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheHint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Object>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<Object>,
}

impl ToolDefinition {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: Value,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema: input_schema.as_object().cloned().unwrap_or_default(),
            output_schema: None,
            freeform: None,
            cache: None,
            metadata: None,
            native: None,
        }
    }

    pub fn with_freeform(mut self, freeform: Option<Freeform>) -> Self {
        self.freeform = freeform;
        self
    }

    /// The required string argument that a freeform custom tool fills.
    pub fn freeform_field(schema: &Object) -> Option<String> {
        Self::freeform_field_with(schema, None)
    }

    /// A format may explicitly name a field among multiple schema properties.
    pub fn freeform_field_with(schema: &Object, freeform: Option<&Freeform>) -> Option<String> {
        let properties = schema.get("properties").and_then(Value::as_object)?;
        let named = freeform.and_then(Freeform::field);
        if named.is_none() && properties.len() != 1 {
            return None;
        }
        let (name, property) = match named {
            Some(name) => properties.get_key_value(name)?,
            None => properties.iter().next()?,
        };
        if property.as_object()?.get("type").and_then(Value::as_str) != Some("string") {
            return None;
        }
        let required = schema.get("required").and_then(Value::as_array)?;
        required
            .iter()
            .any(|r| r.as_str() == Some(name.as_str()))
            .then(|| name.clone())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolNamespace {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub tools: Vec<ToolEntry>,
}

/// `ToolEntry = ToolDefinition | ToolNamespace`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ToolEntry {
    Tool(Box<ToolDefinition>),
    Namespace(ToolNamespace),
}

impl ToolEntry {
    pub fn name(&self) -> &str {
        match self {
            Self::Tool(t) => &t.name,
            Self::Namespace(n) => &n.name,
        }
    }
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Tool(_) => "tool",
            Self::Namespace(_) => "namespace",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolChoiceType {
    Auto,
    None,
    Required,
    Tool,
}

/// `ToolChoice`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolChoice {
    #[serde(rename = "type")]
    pub kind: ToolChoiceType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_parallel_tool_use: Option<bool>,
}

impl ToolChoice {
    /// String input: `auto|none|required` → mode, anything else → named tool.
    pub fn parse(value: &str) -> Self {
        let kind = match value {
            "auto" => ToolChoiceType::Auto,
            "none" => ToolChoiceType::None,
            "required" => ToolChoiceType::Required,
            _ => return Self::named(value),
        };
        Self {
            kind,
            name: None,
            disable_parallel_tool_use: None,
        }
    }
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            kind: ToolChoiceType::Tool,
            name: Some(name.into()),
            disable_parallel_tool_use: None,
        }
    }
}
