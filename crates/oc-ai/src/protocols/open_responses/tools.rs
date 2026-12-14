//! Lowering of tool definitions, custom tools and tool choice.

use super::Adapter;
use crate::error::AIError;
use crate::json::Object;
use crate::protocols::openai_freeform as freeform;
use crate::protocols::openai_freeform::Custom;
use crate::protocols::shared::{ToolChoiceMode, match_tool_choice};
use crate::types::{ToolChoice, ToolDefinition};
use indexmap::IndexMap;
use serde_json::{Value, json};

pub fn lower_tool(protocol_name: &str, tool: &ToolDefinition) -> Result<Value, AIError> {
    if tool.native.is_some() {
        return Err(AIError::invalid_request(format!(
            "{protocol_name} does not support provider-native tool {}",
            tool.name
        )));
    }
    Ok(
        json!({"type": "function", "name": tool.name, "description": tool.description, "parameters": Value::Object(tool.input_schema.clone()), "strict": false}),
    )
}

/// `lowerCustomTool`: a freeform tool as a Responses custom tool.
pub fn lower_custom_tool(tool: &ToolDefinition, custom: &Custom) -> Value {
    let format = match freeform::grammar_for(custom) {
        Some(grammar) => {
            let mut o = Object::new();
            o.insert("type".into(), json!("grammar"));
            o.extend(grammar);
            Value::Object(o)
        }
        None => json!({"type": "text"}),
    };
    json!({"type": "custom", "name": tool.name, "description": freeform::description(tool, custom), "format": format})
}

pub fn lower_tools(
    tools: &[ToolDefinition],
    adapter: &Adapter,
    custom: &IndexMap<String, Custom>,
) -> Result<Vec<Value>, AIError> {
    tools
        .iter()
        .map(|t| match (&t.native, adapter.native_tool) {
            (Some(native), Some(f)) => f(native),
            _ => match custom.get(&t.name) {
                Some(definition) => Ok(lower_custom_tool(t, definition)),
                None => lower_tool(adapter.name, t),
            },
        })
        .collect()
}

/// `namedTool`: a custom tool is chosen as `custom`, any other as `function`.
pub fn named_tool(name: &str, custom: &IndexMap<String, Custom>) -> Value {
    json!({"type": if custom.contains_key(name) { "custom" } else { "function" }, "name": name})
}

pub fn lower_tool_choice(
    protocol_name: &str,
    choice: &ToolChoice,
    custom: &IndexMap<String, Custom>,
) -> Result<Value, AIError> {
    Ok(match match_tool_choice(protocol_name, choice)? {
        ToolChoiceMode::Auto => json!("auto"),
        ToolChoiceMode::None => json!("none"),
        ToolChoiceMode::Required => json!("required"),
        ToolChoiceMode::Tool(name) => named_tool(&name, custom),
    })
}
