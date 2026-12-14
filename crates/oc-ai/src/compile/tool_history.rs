//! Tool history normalization (`tool-history.ts`): pairing tool calls with results and filling gaps.

use crate::types::{
    ContentPart, Message, Role, ToolCallPart, ToolContent, ToolResultPart, ToolResultValue,
};
use indexmap::IndexMap;
use serde_json::Value;

const EMPTY_TOOL_OUTPUT: &str = "(no tool output)";
const MISSING_TOOL_RESULT: &str = "Tool result missing";

/// `normalizeToolHistory`.
pub fn normalize_tool_history(messages: &[Message]) -> Vec<Message> {
    let mut normalized: Vec<Message> = vec![];
    let mut pending: IndexMap<String, ToolCallPart> = IndexMap::new();
    let mut held: Vec<Message> = vec![];

    fn missing(pending: &IndexMap<String, ToolCallPart>) -> Message {
        Message::new(
            Role::Tool,
            pending
                .values()
                .map(|call| {
                    ContentPart::ToolResult(ToolResultPart {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        namespace: call.namespace.clone(),
                        result: ToolResultValue::error(MISSING_TOOL_RESULT),
                        provider_executed: None,
                        cache: None,
                        metadata: None,
                        provider_metadata: None,
                    })
                })
                .collect(),
        )
    }

    for message in messages {
        if matches!(message.role, Role::User | Role::Assistant) {
            if !pending.is_empty() {
                normalized.push(missing(&pending));
            }
            pending.clear();
            normalized.append(&mut held);
        }
        if message.role == Role::Tool {
            let mut content = vec![];
            for part in &message.content {
                match part {
                    ContentPart::ToolResult(result) if result.provider_executed != Some(true) => {
                        let call = pending.shift_remove(&result.id);
                        content.push(ContentPart::ToolResult(normalize_tool_result(
                            result,
                            call.as_ref(),
                        )));
                    }
                    other => content.push(other.clone()),
                }
            }
            if !content.is_empty() {
                let mut m = message.clone();
                m.content = content;
                normalized.push(m);
            }
            if pending.is_empty() {
                normalized.append(&mut held);
            }
            continue;
        }
        if message.role == Role::System && !pending.is_empty() {
            held.push(message.clone());
            continue;
        }
        normalized.push(message.clone());
        if message.role != Role::Assistant {
            continue;
        }
        for part in &message.content {
            if let ContentPart::ToolCall(call) = part
                && call.provider_executed != Some(true)
            {
                pending.insert(call.id.clone(), call.clone());
            }
        }
    }
    if !pending.is_empty() {
        normalized.push(missing(&pending));
    }
    normalized.append(&mut held);
    normalized
}

fn normalize_tool_result(part: &ToolResultPart, call: Option<&ToolCallPart>) -> ToolResultPart {
    let mut named = part.clone();
    if let Some(call) = call {
        named.name = call.name.clone();
        named.namespace = call.namespace.clone();
    }
    match &named.result {
        ToolResultValue::Text(Value::String(s)) if s.is_empty() => {
            named.result = ToolResultValue::text(EMPTY_TOOL_OUTPUT);
        }
        ToolResultValue::Error(Value::String(s)) if s.is_empty() => {
            named.result = ToolResultValue::error(EMPTY_TOOL_OUTPUT);
        }
        ToolResultValue::Content(items) => {
            let value: Vec<ToolContent> = items
                .iter()
                .filter(|i| !matches!(i, ToolContent::Text { text } if text.is_empty()))
                .cloned()
                .collect();
            if value.is_empty() {
                named.result = ToolResultValue::text(EMPTY_TOOL_OUTPUT);
            } else {
                named.result = ToolResultValue::Content(value);
            }
        }
        _ => {}
    }
    named
}
