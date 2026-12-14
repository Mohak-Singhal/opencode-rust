//! Request shaping: the flow's `session.context` / `compaction` / `generate` / `title` hook applied to an `LLMRequest`.

use std::collections::HashMap;
use std::sync::Arc;

use oc_ai::LLMRequest;
use oc_ai::types::{GenerationOptions, SystemPart, ToolDefinition, ToolEntry};
use oc_plugin::HookError;
use oc_schema::types::ModelRef;
use serde_json::{Map, Value, json};

use super::builtin::{
    claude_agent_applies, default_text_verbosity, omit_openai_output_limit, warming_hook,
};
use super::http::http_hooks;
use super::request::model_request;
use super::{Kind, Shaped, model_json};
use crate::plugins::Plugins;

/// `GenerationOptions` field names (`GENERATION_KEYS`).
const GENERATION_KEYS: [&str; 8] = [
    "maxTokens",
    "temperature",
    "topP",
    "topK",
    "frequencyPenalty",
    "presencePenalty",
    "seed",
    "stop",
];

/// The hook's event: the request's system, messages, options and (except for titles) tool definitions.
fn shaping_event(
    kind: Kind,
    session_id: &str,
    agent: &str,
    model: &ModelRef,
    req: &LLMRequest,
    preset: &Option<String>,
    originals: &[ToolDefinition],
) -> Value {
    let mut event = Map::new();
    event.insert("sessionID".into(), json!(session_id));
    event.insert("model".into(), model_json(model));
    if kind != Kind::Title {
        event.insert("agent".into(), json!(agent));
    }
    event.insert(
        "system".into(),
        serde_json::to_value(&req.system).unwrap_or(json!([])),
    );
    event.insert(
        "messages".into(),
        serde_json::to_value(&req.messages).unwrap_or(json!([])),
    );
    let mut options = Map::new();
    if matches!(kind, Kind::Primary | Kind::Compaction)
        && let Some(max) = req.generation.as_ref().and_then(|g| g.max_tokens)
    {
        options.insert("maxTokens".into(), json!(max));
    }
    // Options an earlier built-in hook set (`textVerbosity`).
    for (k, v) in req.provider_options.iter().flatten() {
        options.insert(k.clone(), v.clone());
    }
    event.insert("options".into(), Value::Object(options));
    // A result an internal hook already set (the Copilot utility title).
    if let Some(result) = &preset {
        event.insert("result".into(), json!(result));
    }
    if kind != Kind::Title {
        let tools: Map<String, Value> = originals
            .iter()
            .map(|d| (d.name.clone(), json!({ "description": d.description, "input": Value::Object(d.input_schema.clone()) })))
            .collect();
        event.insert("tools".into(), Value::Object(tools));
    }
    Value::Object(event)
}

/// Applies the hook's `system`, `messages` and `options` to the request.
fn apply_shaping_output(req: &mut LLMRequest, out: &Value) {
    if let Some(system) = out
        .get("system")
        .cloned()
        .and_then(|v| serde_json::from_value::<Vec<SystemPart>>(v).ok())
    {
        req.system = system;
    }
    if let Some(messages) = out
        .get("messages")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
    {
        req.messages = messages;
    }
    let options = out
        .get("options")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let generation: Map<String, Value> = options
        .iter()
        .filter(|(k, _)| GENERATION_KEYS.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let provider: Map<String, Value> = options
        .iter()
        .filter(|(k, _)| !GENERATION_KEYS.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    req.generation = if generation.is_empty() {
        None
    } else {
        serde_json::from_value::<GenerationOptions>(Value::Object(generation)).ok()
    };
    req.provider_options = if provider.is_empty() {
        None
    } else {
        Some(provider)
    };
}

/// Matches the hook's tool entries to the original definitions and rebuilds the request's tools. Returns the
/// advertised name → registered name map.
fn rename_tools(
    req: &mut LLMRequest,
    out: &Value,
    originals: &[ToolDefinition],
) -> HashMap<String, String> {
    // Match by identity first (an unchanged definition moved to a new key), then by key;
    // entries matching neither were invented by a hook and are dropped.
    let mut renames = HashMap::new();
    let mut tools = Vec::new();
    for (name, def) in out
        .get("tools")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
    {
        let description = def
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let input = def.get("input").cloned().unwrap_or(json!({}));
        let moved = originals.iter().find(|o| {
            o.name != name
                && o.description == description
                && Value::Object(o.input_schema.clone()) == input
                && !out["tools"]
                    .as_object()
                    .is_some_and(|t| t.contains_key(&o.name))
        });
        let Some(original) = moved.or_else(|| originals.iter().find(|o| o.name == name)) else {
            continue;
        };
        renames.insert(name.clone(), original.name.clone());
        let mut definition = original.clone();
        definition.name = name;
        definition.description = description;
        definition.input_schema = input.as_object().cloned().unwrap_or_default();
        tools.push(ToolEntry::Tool(Box::new(definition)));
    }
    // Keep provider-native entries (namespaces) as they were.
    tools.extend(
        req.tools
            .iter()
            .filter(|t| !matches!(t, ToolEntry::Tool(_)))
            .cloned(),
    );
    req.tools = tools;
    renames
}

/// Runs the flow's shaping hook on `req` (system, messages, options and, except for titles, the
/// tool definitions) and then `session.model.request`.
// reason: each parameter is an independent input; a parameter struct would only rename them.
#[allow(clippy::too_many_arguments)]
pub async fn shape(
    plugins: &Arc<Plugins>,
    key: &str,
    kind: Kind,
    session_id: &str,
    agent: &str,
    model: &ModelRef,
    req: &mut LLMRequest,
    preset: Option<String>,
    agent_system: Option<&str>,
) -> Result<Shaped, HookError> {
    let mut shaped = Shaped::default();
    let hook = kind.hook();
    // The goal plugin's `context` hook (a `pre` plugin, after the command plugin).
    if kind == Kind::Primary && plugins.builtin_enabled(key, crate::goal::PLUGIN_ID) {
        crate::goal::remind(plugins.db(), session_id, &mut req.messages);
    }
    omit_openai_output_limit(plugins, key, kind, model, req);
    // The Claude Agent plugin's `context` / `generate` / `compaction` hooks (a provider plugin).
    if claude_agent_applies(plugins, key, &model.provider_id) {
        crate::claude_agent::hooks::shape(kind, agent_system, req);
    }
    default_text_verbosity(plugins, key, model, req);
    // The Copilot plugin's `compaction` hook: the request after a compaction routes Auto again.
    if kind == Kind::Compaction
        && model.provider_id == oc_ai::catalog::copilot::PROVIDER_ID
        && plugins.copilot_enabled(key)
    {
        plugins.copilot.compacted(key, session_id);
    }
    // The warming plugin's `context` / `compaction` / `generate` hooks (the last `pre` plugin).
    if kind != Kind::Title && plugins.builtin_enabled(key, crate::warming::PLUGIN_ID) {
        warming_hook(plugins, key, kind, session_id, model, &req.messages);
    }
    if plugins.has_hook(key, hook, Some(&model.provider_id)) {
        let originals: Vec<ToolDefinition> = req
            .tools
            .iter()
            .filter_map(|t| match t {
                ToolEntry::Tool(d) => Some((**d).clone()),
                _ => None,
            })
            .collect();
        let event = shaping_event(kind, session_id, agent, model, req, &preset, &originals);
        let out = plugins.trigger(key, hook, event).await?;
        apply_shaping_output(req, &out);
        if kind != Kind::Title {
            shaped.tools = Some(rename_tools(req, &out, &originals));
        }
        if matches!(kind, Kind::Compaction | Kind::Title) {
            shaped.result = out.get("result").and_then(Value::as_str).map(String::from);
        }
    } else if matches!(kind, Kind::Compaction | Kind::Title) {
        shaped.result = preset;
    }
    // Strip the stored metadata hooks could read, so it never reaches the provider (#63590).
    crate::lower::strip_metadata(&mut req.messages);
    model_request(plugins, key, kind, session_id, agent, model, req).await?;
    shaped.http = http_hooks(plugins, key, kind, session_id, agent, model);
    Ok(shaped)
}
