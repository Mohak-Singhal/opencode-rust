//! v1 (legacy) location configuration schemas and their v2 migrations
//! (`packages/core/src/v1/config/*`).

use serde_json::{Map, Value, json};

use crate::decode::{Object, int, literal, opt, record, req};

mod agent;
mod mcp;
mod provider;

pub use agent::{AGENT_V1_FIELDS, AgentV1, decode_agent, migrate_agent};
pub use mcp::{decode_mcp, migrate_mcp, migrate_mcp_timeout};
pub use provider::{
    CostV1, ModelV1, ProviderV1, compatible_model, decode_model_v1, decode_provider,
    migrate_provider,
};

// ---------------------------------------------------------------------------------------------
// Helpers shared with normalize
// ---------------------------------------------------------------------------------------------

/// Renames retired provider IDs in V1 fields and the shared top-level model.
pub fn provider_id(input: &str) -> String {
    match input {
        "azure-cognitive-services" => "azure".into(),
        "google-vertex-anthropic" => "google-vertex".into(),
        other => other.into(),
    }
}

/// Map v1 permission/tool keys onto their renamed v2 tool actions.
pub fn normalize_action(action: &str) -> String {
    match action {
        "write" | "patch" | "apply_patch" => "edit".into(),
        "task" => "subagent".into(),
        "bash" => "shell".into(),
        other => other.into(),
    }
}

/// JavaScript truthiness of a JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `ConfigMigrateV1.modelSelection` → encoded `{ providerID, model, variant? }`. The reference is a
/// `Config.ModelSelection` short form, so `provider/model#variant` keeps its inline variant, which wins over the
/// separate one (2.2.7).
pub fn model_selection(input: Option<&str>, variant: Option<&str>) -> Option<Value> {
    let selection = crate::schema::ModelSelection::parse(input?)?;
    let selected = selection.variant.as_deref().or(variant);
    let mut out = Map::new();
    out.insert(
        "providerID".into(),
        Value::String(provider_id(&selection.provider_id)),
    );
    out.insert("model".into(), Value::String(selection.model));
    if let Some(v) = selected
        && !v.is_empty()
        && !v.contains('#')
    {
        out.insert("variant".into(), Value::String(v.into()));
    }
    Some(Value::Object(out))
}

/// `Provider.aisdk`: prefix `aisdk:` unless already present.
pub fn aisdk(value: &str) -> String {
    if value.starts_with("aisdk:") {
        value.to_string()
    } else {
        format!("aisdk:{value}")
    }
}

fn insert_opt(map: &mut Map<String, Value>, key: &str, value: Option<Value>) {
    if let Some(v) = value {
        map.insert(key.into(), v);
    }
}

// ---------------------------------------------------------------------------------------------
// Permission (`v1/config/permission.ts`)
// ---------------------------------------------------------------------------------------------

/// `Action = "ask" | "allow" | "deny"`
pub fn decode_action(value: &Value) -> Option<String> {
    literal(value, &["ask", "allow", "deny"]).map(str::to_string)
}

/// v1 permission rule: an action or ordered `[resource, action]` entries.
#[derive(Debug, Clone, PartialEq)]
pub enum PermissionRuleV1 {
    Action(String),
    Entries(Vec<(String, String)>),
}

/// Decoded `ConfigPermissionV1.Info` (ordered entries).
pub type PermissionV1 = Vec<(String, PermissionRuleV1)>;

const ACTION_ONLY: &[&str] = &["question", "websearch", "doom_loop"];

pub fn decode_permission(value: &Value) -> Option<PermissionV1> {
    let object: Object = match value {
        Value::String(_) => {
            let action = decode_action(value)?;
            let mut m = Map::new();
            m.insert("*".into(), Value::String(action));
            m
        }
        Value::Object(o) => o.clone(),
        _ => return None,
    };
    let mut out = Vec::new();
    for (key, raw) in &object {
        let rule = if let Some(action) = decode_action(raw) {
            PermissionRuleV1::Action(action)
        } else {
            let o = record(raw)?;
            let entries = o
                .iter()
                .map(|(resource, effect)| Some((resource.clone(), decode_action(effect)?)))
                .collect::<Option<Vec<_>>>()?;
            PermissionRuleV1::Entries(entries)
        };
        out.push((key.clone(), rule));
    }
    if out.iter().any(|(k, r)| {
        ACTION_ONLY.contains(&k.as_str()) && !matches!(r, PermissionRuleV1::Action(_))
    }) {
        return None;
    }
    Some(out)
}

fn permission_rules(info: &PermissionV1) -> Option<Value> {
    let mut rules = Vec::new();
    for (key, rule) in info {
        let action = normalize_action(key);
        match rule {
            PermissionRuleV1::Action(effect) => {
                rules.push(json!({ "action": action, "resource": "*", "effect": effect }))
            }
            PermissionRuleV1::Entries(entries) => {
                for (resource, effect) in entries {
                    rules.push(json!({ "action": action, "resource": resource, "effect": effect }));
                }
            }
        }
    }
    if rules.is_empty() {
        None
    } else {
        Some(Value::Array(rules))
    }
}

// ---------------------------------------------------------------------------------------------
// Command (`v1/config/command.ts`)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct CommandV1 {
    pub template: String,
    pub description: Option<String>,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub variant: Option<String>,
    pub subtask: Option<bool>,
}

pub fn decode_command(value: &Value) -> Option<CommandV1> {
    let o = record(value)?;
    Some(CommandV1 {
        template: req(o, "template")?,
        description: opt(o, "description")?,
        agent: opt(o, "agent")?,
        model: opt(o, "model")?,
        variant: opt(o, "variant")?,
        subtask: opt(o, "subtask")?,
    })
}

/// `ConfigMigrateV1.migrateCommand` (not yet canonicalized).
pub fn migrate_command(command: &CommandV1) -> Value {
    let mut out = Map::new();
    out.insert("template".into(), Value::String(command.template.clone()));
    insert_opt(
        &mut out,
        "description",
        command.description.clone().map(Value::String),
    );
    insert_opt(&mut out, "agent", command.agent.clone().map(Value::String));
    insert_opt(
        &mut out,
        "model",
        model_selection(command.model.as_deref(), command.variant.as_deref()),
    );
    insert_opt(&mut out, "subagent", command.subtask.map(Value::Bool));
    Value::Object(out)
}

// ---------------------------------------------------------------------------------------------
// Plugin (`v1/config/plugin.ts`)
// ---------------------------------------------------------------------------------------------

/// `string | [string, Record<string, unknown>]`
pub fn decode_plugin_spec(value: &Value) -> Option<Value> {
    if value.is_string() {
        return Some(value.clone());
    }
    let items = value.as_array()?;
    if items.len() != 2 {
        return None;
    }
    let package = items[0].as_str()?;
    let options = record(&items[1])?;
    Some(json!({ "package": package, "options": options }))
}

#[allow(dead_code)]
fn _int_unused(v: &Value) -> Option<i64> {
    int(v)
}
