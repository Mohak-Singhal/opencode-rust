//! Chronological tool declarations and model-capability-controlled in-place updates.
//! Port of packages/ai/src/tool-updates.ts.

use crate::types::{LLMRequest, Role, ToolChanges, ToolEntry};
use std::collections::{HashMap, HashSet};

fn fold(tools: &[ToolEntry], add: &[ToolEntry], remove: &[String]) -> Vec<ToolEntry> {
    let additions: HashMap<&str, &ToolEntry> = add.iter().map(|tool| (tool.name(), tool)).collect();
    let mut kept: Vec<ToolEntry> = tools
        .iter()
        .filter(|tool| !remove.iter().any(|name| name == tool.name()))
        .map(|tool| additions.get(tool.name()).copied().unwrap_or(tool).clone())
        .collect();
    let known: HashSet<String> = kept.iter().map(|tool| tool.name().to_owned()).collect();
    for tool in add {
        if !known.contains(tool.name()) && !kept.iter().any(|item| item.name() == tool.name()) {
            kept.push(tool.clone());
        }
    }
    kept
}

struct Step {
    index: usize,
    native: bool,
    tools: Vec<ToolEntry>,
    changes: ToolChanges,
}

/// Rewrite tool markers into their canonical baseline declaration, keeping only markers
/// this selected route/model can send in place. Ineligible markers fold into the prefix.
pub fn plan(request: &LLMRequest) -> LLMRequest {
    let changes: Vec<(usize, &ToolChanges)> = request
        .messages
        .iter()
        .enumerate()
        .filter_map(|(i, message)| {
            (message.role == Role::System).then_some((i, message.tools.as_ref()?))
        })
        .collect();
    if changes.is_empty() {
        return request.clone();
    }
    let first_turn = request
        .messages
        .iter()
        .position(|message| message.role != Role::System);
    let kinds = &request.model.route.tool_updates;
    let in_place =
        request.model.route.id == "openai-responses" && kinds.iter().any(|kind| kind == "add");
    let mut state = request.tools.clone();
    let mut declared: HashSet<String> = state.iter().map(|tool| tool.name().to_owned()).collect();
    let mut steps = Vec::with_capacity(changes.len());
    for (index, change) in changes {
        let before = state.clone();
        state = fold(&before, &change.add, &change.remove);
        let added_names: HashSet<&str> = change.add.iter().map(ToolEntry::name).collect();
        let removed: Vec<String> = before
            .iter()
            .filter(|tool| {
                change.remove.iter().any(|name| name == tool.name())
                    && !added_names.contains(tool.name())
            })
            .map(|tool| tool.name().to_owned())
            .collect();
        let added_kinds: Vec<&str> = change
            .add
            .iter()
            .map(|tool| {
                if declared.contains(tool.name()) {
                    "replace"
                } else {
                    "add"
                }
            })
            .collect();
        // Namespace replacement can implicitly withdraw nested tool names, even
        // without an explicit remove marker (upstream withdrawnTools).
        let before_names: HashSet<String> = crate::protocols::shared::flatten_tools(&before)
            .iter()
            .map(|tool| tool.name.clone())
            .collect();
        let after_names: HashSet<String> = crate::protocols::shared::flatten_tools(&state)
            .iter()
            .map(|tool| tool.name.clone())
            .collect();
        let needed_remove =
            !removed.is_empty() || before_names.difference(&after_names).next().is_some();
        let native = first_turn.is_some_and(|first| index > first) && in_place
            && (!needed_remove || kinds.iter().any(|kind| kind == "remove"))
            && added_kinds.iter().all(|kind| kinds.iter().any(|supported| supported == kind))
            // Hosted tools are not re-declared in additional_tools.
            && change.add.iter().all(|entry| !matches!(entry,ToolEntry::Tool(tool) if tool.native.is_some()));
        declared.extend(change.add.iter().map(|tool| tool.name().to_owned()));
        steps.push(Step {
            index,
            native,
            tools: state.clone(),
            changes: ToolChanges {
                add: change.add.clone(),
                remove: removed,
            },
        });
    }
    let cut = steps.iter().rposition(|step| !step.native);
    let mut projected = request.clone();
    if let Some(index) = cut {
        projected.tools = steps[index].tools.clone();
    }
    let kept: HashMap<usize, ToolChanges> = steps
        .iter()
        .skip(cut.map(|index| index + 1).unwrap_or(0))
        .filter(|step| !step.changes.add.is_empty() || !step.changes.remove.is_empty())
        .map(|step| (step.index, step.changes.clone()))
        .collect();
    projected.messages = request
        .messages
        .iter()
        .enumerate()
        .filter_map(|(index, message)| {
            if message.role != Role::System || message.tools.is_none() {
                return Some(message.clone());
            }
            let mut item = message.clone();
            item.tools = kept.get(&index).cloned();
            (item.tools.is_some() || !item.content.is_empty()).then_some(item)
        })
        .collect();
    projected
}

/// The set of ever-declared tools in both request head and chronological markers.
pub fn all_definitions(request: &LLMRequest) -> Vec<ToolEntry> {
    let mut tools = request.tools.clone();
    for change in request
        .messages
        .iter()
        .filter_map(|message| message.tools.as_ref())
    {
        tools = fold(&tools, &change.add, &change.remove);
    }
    tools
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocols::openai_responses;
    use crate::types::*;
    use serde_json::json;
    fn tool(name: &str) -> ToolEntry {
        ToolEntry::Tool(Box::new(ToolDefinition::new(
            name,
            name,
            json!({"type":"object"}),
        )))
    }
    fn base() -> LLMRequest {
        let model = openai_responses::route().model("gpt-6").unwrap();
        LLMRequest::new(model)
            .tool(ToolDefinition::new("a", "a", json!({"type":"object"})))
            .message(Message::user_text("hi"))
            .message(Message::tool_update(vec![tool("b")], vec![]))
            .message(Message::user_text("continue"))
    }

    #[test]
    fn folds_all_markers_without_model_update_capabilities() {
        let original = base();
        let planned = plan(&original);
        assert_eq!(
            planned
                .tools
                .iter()
                .map(ToolEntry::name)
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert_eq!(planned.messages.len(), 2);
    }
    #[test]
    fn keeps_supported_addition_in_its_original_turn() {
        let mut original = base();
        original.model = original.model.map_route(|mut route| {
            route.tool_updates = vec!["add".into(), "remove".into(), "replace".into()];
            route
        });
        let planned = plan(&original);
        assert_eq!(planned.tools.len(), 1);
        assert_eq!(
            planned.messages[1].tools.as_ref().unwrap().add[0].name(),
            "b"
        );
        assert_eq!(planned.messages.len(), 3);
    }
}
