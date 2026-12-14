//! Serialization and compatibility codecs for plugin-domain values.

use std::collections::HashMap;
use std::hash::Hasher;
use std::path::PathBuf;

use oc_schema::Metadata;
use oc_tools::tool::{DefinitionContext, ToolOptions};
use oc_tools::{Registry, Tool, ToolDefinition, ToolResult};
use serde_json::{Value, json};

use super::tool_handle;

/// Decoded catalog transform results.
pub(super) enum CatalogValue {
    Providers(indexmap::IndexMap<String, oc_ai::catalog::ProviderRecord>),
    Models(
        indexmap::IndexMap<String, indexmap::IndexMap<String, oc_ai::catalog::ModelInfo>>,
        Option<(String, String)>,
    ),
}

/// An `io::Write` that hashes what is written (fingerprints without building the JSON text).
#[derive(Default)]
pub(super) struct HashWriter(pub(super) std::collections::hash_map::DefaultHasher);

impl std::io::Write for HashWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A provider record as the `provider` domain value carries it.
pub(super) fn record_json(record: &oc_ai::catalog::ProviderRecord) -> Value {
    let mut v = json!({
        "provider": record.provider,
        "models": record.models.values().collect::<Vec<_>>(),
        "voices": record.voices,
    });
    if let Some(key) = &record.source_connection {
        v["sourceConnection"] = match key.split_once(':') {
            Some(("credential", id)) => json!({ "type": "credential", "id": id }),
            Some(("env", name)) => json!({ "type": "env", "name": name }),
            _ => json!(key),
        };
    }
    v
}

pub(super) fn record_from_json(v: &Value) -> Option<oc_ai::catalog::ProviderRecord> {
    let mut provider: oc_ai::catalog::ProviderInfo =
        serde_json::from_value(v.get("provider")?.clone()).ok()?;
    // Plugin editor mutations happen in the sidecar, after the native catalog fold. Apply the
    // same AISDK-native package and option rewrite the core editor runs for provider.update.
    oc_ai::catalog::native::rewrite_provider(&mut provider);
    let mut models = indexmap::IndexMap::new();
    for model in v
        .get("models")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        if let Ok(mut model) = serde_json::from_value::<oc_ai::catalog::ModelInfo>(model) {
            model.provider_id = provider.id.clone();
            // Provider transforms can add or edit embedded model definitions too.
            oc_ai::catalog::native::rewrite_model(&mut model, Some(&provider));
            models.insert(model.id.clone(), model);
        }
    }
    let voices = v
        .get("voices")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|voice| {
            serde_json::from_value::<oc_ai::catalog::VoiceEntry>(voice.clone()).ok()
        })
        .collect();
    let source_connection = v.get("sourceConnection").and_then(|c| match c {
        Value::String(s) => Some(s.clone()),
        Value::Object(o) => match o.get("type").and_then(Value::as_str) {
            Some("credential") => Some(format!("credential:{}", o.get("id")?.as_str()?)),
            Some("env") => Some(format!("env:{}", o.get("name")?.as_str()?)),
            _ => None,
        },
        _ => None,
    });
    Some(oc_ai::catalog::ProviderRecord {
        provider,
        models,
        voices,
        source_connection,
    })
}

/// `Skill.Info` JSON.
pub fn skill_json(skill: &oc_config::sources::Skill) -> Value {
    let mut v = json!({ "id": skill.id, "name": skill.name });
    if let Some(d) = &skill.description {
        v["description"] = json!(d);
    }
    if let Some(a) = skill.autoinvoke {
        v["autoinvoke"] = json!(a);
    }
    v["path"] = json!(skill.path.display().to_string());
    v["content"] = json!(skill.content);
    v
}

pub(super) fn skill_from_json(v: &Value) -> Option<oc_config::sources::Skill> {
    Some(oc_config::sources::Skill {
        id: v.get("id")?.as_str()?.to_string(),
        name: v
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        description: v
            .get("description")
            .and_then(Value::as_str)
            .map(String::from),
        autoinvoke: v.get("autoinvoke").and_then(Value::as_bool),
        path: PathBuf::from(v.get("path").and_then(Value::as_str).unwrap_or_default()),
        content: v
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        files: Vec::new(),
    })
}

/// The skill domain's virtual files as they cross the sidecar: `[[id, [[path, text], ...]], ...]` (`Skill.Data.files`).
pub(super) fn skill_files_json(skills: &[oc_config::sources::Skill]) -> Value {
    Value::Array(
        skills
            .iter()
            .filter(|s| !s.files.is_empty())
            .map(|s| json!([s.id, s.files]))
            .collect(),
    )
}

pub(super) fn skill_files_from_json(v: Option<&Value>) -> HashMap<String, Vec<(String, String)>> {
    let mut out = HashMap::new();
    for item in v.and_then(Value::as_array).into_iter().flatten() {
        let (Some(id), Some(entries)) = (
            item.get(0).and_then(Value::as_str),
            item.get(1).and_then(Value::as_array),
        ) else {
            continue;
        };
        let files: Vec<(String, String)> = entries
            .iter()
            .filter_map(|e| {
                Some((
                    e.get(0)?.as_str()?.to_string(),
                    e.get(1)?.as_str()?.to_string(),
                ))
            })
            .collect();
        if !files.is_empty() {
            out.insert(id.to_string(), files);
        }
    }
    out
}

fn options_json(options: &ToolOptions) -> Value {
    let mut v = serde_json::Map::new();
    if let Some(ns) = &options.namespace {
        v.insert("namespace".into(), json!(ns));
    }
    if let Some(p) = &options.permission {
        v.insert("permission".into(), json!(p));
    }
    // 2.4.1 pins a tool with `codemode: { pinned: true }` (#65208).
    if options.codemode && options.pinned {
        v.insert("codemode".into(), json!({ "pinned": true }));
    } else {
        v.insert("codemode".into(), json!(options.codemode));
    }
    Value::Object(v)
}

/// `options`: `codemode` is a boolean or, since 2.4.1, an object (`{ pinned?, description?, input?, output? }`) that
/// keeps the tool in Code Mode; `pinned` there wins over the older top-level `pinned`.
pub(super) fn options_from_json(v: Option<&Value>) -> ToolOptions {
    let get = |k: &str| v.and_then(|o| o.get(k));
    let codemode = get("codemode");
    let pinned = codemode
        .and_then(|c| c.get("pinned"))
        .and_then(Value::as_bool)
        .or_else(|| get("pinned").and_then(Value::as_bool));
    ToolOptions {
        namespace: get("namespace").and_then(Value::as_str).map(String::from),
        permission: get("permission").and_then(Value::as_str).map(String::from),
        codemode: codemode.and_then(Value::as_bool) != Some(false),
        pinned: pinned == Some(true),
    }
}

/// A plugin tool's Code Mode definition (`definition(tool, true)`): `options.codemode`'s description and JSON
/// Schemas over the direct ones.
pub(super) fn codemode_overrides(
    definition: ToolDefinition,
    options: Option<&Value>,
) -> Option<ToolDefinition> {
    let overrides = options
        .and_then(|o| o.get("codemode"))
        .filter(|c| c.is_object())?;
    if ["description", "input", "output"]
        .iter()
        .all(|k| overrides.get(*k).is_none_or(Value::is_null))
    {
        return None;
    }
    let mut definition = definition;
    if let Some(description) = overrides.get("description").and_then(Value::as_str) {
        definition.description = description.to_string();
    }
    if let Some(input) = overrides.get("input").filter(|v| v.is_object()) {
        definition.input_schema = input.clone();
    }
    if let Some(output) = overrides.get("output").filter(|v| v.is_object()) {
        definition.output_schema = Some(output.clone());
    }
    Some(definition)
}

/// One registered tool as it crosses the sidecar (`Tool.Info & { id }`), its executor a native handle.
pub fn tool_json(id: &str, tool: &dyn Tool) -> Value {
    let definition = tool.definition(&DefinitionContext::default());
    let mut v = json!({
        "id": id,
        "name": tool.name(),
        "description": definition.description,
        "input": definition.input_schema,
    });
    if let Some(freeform) = &definition.freeform {
        v["freeform"] = json!(freeform);
    }
    if let Some(output) = definition.output_schema {
        v["output"] = output;
    }
    v["options"] = options_json(&tool.options());
    v["execute"] = json!({ "$fn": tool_handle(id) });
    v
}

/// The tool domain value of a registry (`{tools, namespaces}`).
pub fn tool_value(registry: &Registry) -> Value {
    let tools: Vec<Value> = registry
        .list()
        .into_iter()
        .map(|(id, tool)| tool_json(&id, tool.as_ref()))
        .collect();
    let namespaces: Vec<Value> = registry
        .namespaces()
        .iter()
        .map(|n| json!({ "name": n.name, "description": n.description }))
        .collect();
    json!({ "tools": tools, "namespaces": namespaces })
}

pub(super) fn same_definition(before: &Value, after: &Value) -> bool {
    // A helper bundle that predates `freeform` sends no such key; that keeps the native tool's encoding.
    ["name", "description", "input", "output", "options"]
        .iter()
        .all(|k| before.get(*k) == after.get(*k))
        && (after.get("freeform").is_none() || before.get("freeform") == after.get("freeform"))
}

pub(super) fn result_json(result: &ToolResult) -> Value {
    let mut v = serde_json::Map::new();
    if let Some(output) = &result.output {
        v.insert("output".into(), output.clone());
    }
    v.insert(
        "content".into(),
        serde_json::to_value(&result.content).unwrap_or(json!([])),
    );
    if let Some(metadata) = &result.metadata {
        v.insert(
            "metadata".into(),
            Value::Object(metadata.clone().into_iter().collect()),
        );
    }
    Value::Object(v)
}

pub(super) fn metadata_of(v: Option<&Value>) -> Option<Metadata> {
    v.and_then(Value::as_object)
        .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
}
