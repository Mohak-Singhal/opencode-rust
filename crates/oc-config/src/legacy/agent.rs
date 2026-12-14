//! v1 agent schema (`v1/config/agent.ts`): decoding and migration to the v2 agent shape.

use indexmap::IndexMap;
use serde_json::{Map, Number, Value, json};

use crate::decode::{Decode, finite, literal, opt, opt_with, positive_int, record};

use super::{
    PermissionRuleV1, PermissionV1, decode_permission, insert_opt, model_selection,
    permission_rules,
};

/// Decoded (and decode-time normalized) `ConfigAgentV1.Info`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AgentV1 {
    pub model: Option<String>,
    pub variant: Option<String>,
    pub temperature: Option<Number>,
    pub top_p: Option<Number>,
    pub prompt: Option<String>,
    pub disable: Option<bool>,
    pub description: Option<String>,
    pub mode: Option<String>,
    pub hidden: Option<bool>,
    /// `options` plus unknown keys moved in by decode normalization.
    pub options: Map<String, Value>,
    pub color: Option<String>,
    pub steps: Option<u64>,
    /// Merged `tools` + `permission` entries.
    pub permission: PermissionV1,
}

/// Declared field names of the v1 agent schema.
pub const AGENT_V1_FIELDS: &[&str] = &[
    "model",
    "variant",
    "temperature",
    "top_p",
    "prompt",
    "tools",
    "disable",
    "description",
    "mode",
    "hidden",
    "options",
    "color",
    "steps",
    "maxSteps",
    "permission",
];

fn decode_v1_color(value: &Value) -> Option<String> {
    let s = value.as_str()?;
    if crate::schema::is_hex_color(s)
        || [
            "primary",
            "secondary",
            "accent",
            "success",
            "warning",
            "error",
            "info",
        ]
        .contains(&s)
    {
        Some(s.to_string())
    } else {
        None
    }
}

/// `Entries(Schema.Boolean)`: a non-array object whose values are booleans.
fn decode_bool_entries(value: &Value) -> Option<Vec<(String, bool)>> {
    record(value)?
        .iter()
        .map(|(k, v)| Some((k.clone(), v.as_bool()?)))
        .collect()
}

pub fn decode_agent(value: &Value) -> Option<AgentV1> {
    let o = record(value)?;
    let model: Option<String> = opt(o, "model")?;
    let variant: Option<String> = opt(o, "variant")?;
    let temperature = opt_with(o, "temperature", finite)?;
    let top_p = opt_with(o, "top_p", finite)?;
    let prompt: Option<String> = opt(o, "prompt")?;
    let tools = opt_with(o, "tools", decode_bool_entries)?;
    let disable: Option<bool> = opt(o, "disable")?;
    let description: Option<String> = opt(o, "description")?;
    let mode = opt_with(o, "mode", |v| {
        literal(v, &["subagent", "primary", "all"]).map(str::to_string)
    })?;
    let hidden: Option<bool> = opt(o, "hidden")?;
    let options: Option<Map<String, Value>> = opt_with(o, "options", |v| record(v).cloned())?;
    let color = opt_with(o, "color", decode_v1_color)?;
    let steps = opt_with(o, "steps", positive_int)?;
    let max_steps = opt_with(o, "maxSteps", positive_int)?;
    let permission = opt_with(o, "permission", decode_permission)?;

    // normalize: unknown keys (not fields ∪ name) move into options.
    let mut options = options.unwrap_or_default();
    for (key, value) in o {
        if key == "name" || AGENT_V1_FIELDS.contains(&key.as_str()) {
            continue;
        }
        options.insert(key.clone(), value.clone());
    }
    // A Map keeps each key's first position when a later entry overrides it.
    let mut merged: IndexMap<String, PermissionRuleV1> = IndexMap::new();
    for (tool, enabled) in tools.unwrap_or_default() {
        let action = if enabled { "allow" } else { "deny" };
        let key = if tool == "write" || tool == "patch" {
            "edit".to_string()
        } else {
            tool
        };
        merged.insert(key, PermissionRuleV1::Action(action.into()));
    }
    for (key, rule) in permission.unwrap_or_default() {
        merged.insert(key, rule);
    }
    Some(AgentV1 {
        model,
        variant,
        temperature,
        top_p,
        prompt,
        disable,
        description,
        mode,
        hidden,
        options,
        color,
        steps: steps.or(max_steps),
        permission: merged.into_iter().collect(),
    })
}

/// `ConfigMigrateV1.migrateAgent` → canonical encoded `ConfigAgent.Info`.
pub fn migrate_agent(info: &AgentV1) -> Value {
    let mut body = info.options.clone();
    if let Some(t) = &info.temperature {
        body.insert("temperature".into(), Value::Number(t.clone()));
    }
    if let Some(t) = &info.top_p {
        body.insert("top_p".into(), Value::Number(t.clone()));
    }
    let mut out = Map::new();
    insert_opt(
        &mut out,
        "model",
        model_selection(info.model.as_deref(), info.variant.as_deref()),
    );
    if !body.is_empty() {
        out.insert("request".into(), json!({ "body": body }));
    }
    insert_opt(&mut out, "system", info.prompt.clone().map(Value::String));
    insert_opt(
        &mut out,
        "description",
        info.description.clone().map(Value::String),
    );
    insert_opt(&mut out, "mode", info.mode.clone().map(Value::String));
    insert_opt(&mut out, "hidden", info.hidden.map(Value::Bool));
    insert_opt(
        &mut out,
        "color",
        info.color.as_ref().map(|c| {
            Value::String(if c.starts_with('#') {
                c.clone()
            } else {
                "#aaaaaa".into()
            })
        }),
    );
    insert_opt(
        &mut out,
        "steps",
        info.steps.map(|s| Value::Number(s.into())),
    );
    insert_opt(&mut out, "disabled", info.disable.map(Value::Bool));
    insert_opt(&mut out, "permissions", permission_rules(&info.permission));
    let value = Value::Object(out);
    crate::schema::Agent::decode(&value)
        .map(|a| crate::decode::encode(&a))
        .unwrap_or(value)
}
