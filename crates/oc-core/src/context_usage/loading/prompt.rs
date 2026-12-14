//! Prompt resolution: instruction text splitting, system slices and live tool parts.

use super::super::{CatalogLookup, ItemRef, LivePrompt, PromptPart, PromptSource};
use crate::context_usage::attribution::{ResolvedPrompt, Slice};
use crate::context_usage::classify::{
    BucketID, GlobalPaths, bucket_for_source, estimate_tokens, is_global_agents_path, js_len,
    prompt_chars_per_token,
};
use crate::context_usage::wire::{safe_json, str_at};
use oc_schema::types::ModelRef;
use serde_json::{Value, json};

fn optimize_base(model: &ModelRef, model_name: &str, tools: &[String]) -> String {
    let identity = crate::prompt::ModelIdentity {
        id: &model.id,
        name: model_name,
        provider_id: &model.provider_id,
    };
    let tool_refs: Vec<&str> = tools.iter().map(String::as_str).collect();
    crate::prompt::system_parts(None, &tool_refs, &identity, "")
        .first()
        .cloned()
        .unwrap_or_default()
}

fn identity_text(model_name: &str, model: &ModelRef) -> String {
    format!(
        "# Your Model\n- Name: {model_name}\n- Provider ID: {}\n- Model ID: {}",
        model.provider_id, model.id
    )
}

fn split_blocks(text: &str) -> Vec<&str> {
    let mut blocks = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("\n\nInstructions from: ") {
        let cut = at + 2;
        blocks.push(&rest[..cut]);
        rest = &rest[cut..];
    }
    blocks.push(rest);
    blocks
}

fn is_file_entry(v: &Value) -> bool {
    v.is_object()
        && v.get("path").is_some_and(Value::is_string)
        && v.get("content").is_some_and(Value::is_string)
}

// Prompt resolution (`resolvePrompt`).
pub(super) fn resolve_prompt(
    model: Option<&ModelRef>,
    catalog: Option<CatalogLookup>,
    raw_values: &std::collections::BTreeMap<String, Value>,
    keep: bool,
    paths: &GlobalPaths,
    live: Option<&LivePrompt>,
) -> ResolvedPrompt {
    let model_name: Option<String> = model.map(|m| {
        catalog
            .and_then(|c| c(m))
            .map(|lite| lite.name)
            .unwrap_or_else(|| m.id.clone())
    });
    let agent_system = live
        .and_then(|l| l.agent_system.clone())
        .filter(|s| !s.is_empty());
    let tool_names: Vec<String> = match live {
        Some(l) => l.tools.iter().map(|t| t.name.clone()).collect(),
        None => {
            if raw_values.contains_key("core/codemode") {
                vec!["execute".into()]
            } else {
                Vec::new()
            }
        }
    };
    let tool_refs: Vec<&str> = tool_names.iter().map(String::as_str).collect();
    let raw_base = agent_system
        .clone()
        .unwrap_or_else(|| crate::prompt::render(crate::prompt::SYSTEM, &tool_refs));
    let base_text = if agent_system.is_some() {
        raw_base.clone()
    } else if let Some(model) = &model {
        optimize_base(
            model,
            model_name.as_deref().unwrap_or(model.id.as_str()),
            &tool_names,
        )
    } else {
        raw_base.clone()
    };
    let base_src = if agent_system.is_some() {
        format!(
            "agent/{}",
            live.map(|l| l.agent_id.as_str()).unwrap_or_default()
        )
    } else if base_text != raw_base {
        "core/system-model".into()
    } else {
        "core/system".into()
    };

    let mut slices = SystemSlices {
        system: Vec::new(),
        keep,
        paths,
        slot: 0,
    };
    if !base_text.is_empty() {
        let label = if agent_system.is_some() {
            format!(
                "Agent prompt: {}",
                live.map(|l| l.agent_id.as_str()).unwrap_or_default()
            )
        } else if base_text != raw_base && model.is_some() {
            format!(
                "Model system prompt ({})",
                model.expect("guarded by model.is_some()").id
            )
        } else {
            "Base harness prompt".into()
        };
        slices.add(
            "system[0]".into(),
            &base_src,
            label,
            BucketID::Baseline,
            &base_text,
            ItemRef::system(&base_src),
        );
    }
    if let (Some(model), Some(name)) = (model, &model_name) {
        let id_text = identity_text(name, model);
        let wire = format!("system[{}]", slices.system.len());
        slices.add(
            wire,
            "plugin/identity",
            "Model identity".into(),
            BucketID::Baseline,
            &id_text,
            ItemRef::system("plugin/identity"),
        );
    }

    slices.slot = slices.system.len();
    match live {
        Some(l) => {
            for (key, text) in &l.rendered {
                slices.push_instr(key, text);
            }
        }
        None => push_raw_instructions(&mut slices, raw_values),
    }

    let tools = live_tools(live, keep);
    ResolvedPrompt {
        source: if live.is_some() {
            PromptSource::Live
        } else {
            PromptSource::Estimated
        },
        system: slices.system,
        tools,
    }
}

/// The system prompt's slices as they are resolved, each at the wire slot it is sent in.
pub(super) struct SystemSlices<'p> {
    pub(super) system: Vec<Slice>,
    keep: bool,
    paths: &'p GlobalPaths,
    /// The wire slot of the instruction slices.
    pub(super) slot: usize,
}

impl SystemSlices<'_> {
    fn add(
        &mut self,
        wire: String,
        source: &str,
        label: String,
        category: BucketID,
        text: &str,
        r#ref: ItemRef,
    ) {
        let tokens = estimate_tokens(js_len(text) as i64, prompt_chars_per_token(source));
        self.system.push(Slice {
            wire,
            source: source.to_string(),
            label,
            category,
            chars: js_len(text) as i64,
            tokens,
            text: self.keep.then(|| text.to_string()),
            r#ref,
        });
    }

    /// One instruction source; AGENTS-style instruction files split into a slice per file.
    fn push_instr(&mut self, key: &str, text: &str) {
        if text.is_empty() {
            return;
        }
        let wire = format!("system[{}] · {key}", self.slot);
        if key == "core/instructions" || key == "core/cwd-instructions" {
            for block in split_blocks(text) {
                if block.is_empty() {
                    continue;
                }
                let line = block.lines().next().unwrap_or_default();
                let file = line
                    .strip_prefix("Instructions from: ")
                    .map(|f| f.trim().to_string())
                    .unwrap_or_default();
                let cat = if !file.is_empty() && is_global_agents_path(&file, self.paths) {
                    BucketID::AgentsGlobal
                } else {
                    BucketID::AgentsLocal
                };
                self.add(
                    wire.clone(),
                    key,
                    if file.is_empty() {
                        key.into()
                    } else {
                        file.clone()
                    },
                    cat,
                    block,
                    ItemRef::instruction(key, (!file.is_empty()).then_some(file)),
                );
            }
            return;
        }
        let (label, name) = if let Some(rest) = key.strip_prefix("api/") {
            (rest.to_string(), Some(rest.to_string()))
        } else {
            (key.strip_prefix("core/").unwrap_or(key).to_string(), None)
        };
        self.add(
            wire,
            key,
            label,
            bucket_for_source(key),
            text,
            ItemRef::instruction(key, name),
        );
    }
}

/// Without a live prompt: the stored instruction values, rendered as the runner would send them.
fn push_raw_instructions(
    slices: &mut SystemSlices<'_>,
    raw_values: &std::collections::BTreeMap<String, Value>,
) {
    for (key, val) in raw_values {
        if key == "core/codemode"
            && let Ok(summary) =
                serde_json::from_value::<oc_codemode::catalog::Summary>(val.clone())
        {
            let rendered = oc_codemode::catalog::render(&summary);
            slices.push_instr(key, &rendered);
            continue;
        }
        if key == "core/instructions" || key == "core/cwd-instructions" {
            let files: Vec<&Value> = match val {
                Value::Array(a) => a.iter().filter(|v| is_file_entry(v)).collect(),
                v if is_file_entry(v) => vec![v],
                _ => Vec::new(),
            };
            if !files.is_empty() {
                let text = files
                    .iter()
                    .map(|f| {
                        format!(
                            "Instructions from: {}\n{}",
                            str_at(f, "path"),
                            str_at(f, "content")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n");
                slices.push_instr(key, &text);
                continue;
            }
        }
        let text = match val {
            Value::String(s) => s.clone(),
            other => safe_json(other),
        };
        slices.push_instr(key, &text);
    }
}

/// The live prompt's tool definitions as sent.
fn live_tools(live: Option<&LivePrompt>, keep: bool) -> Vec<PromptPart> {
    match live {
        Some(l) => l
            .tools
            .iter()
            .filter_map(|t| {
                let text = format!(
                    "{{\"name\":{},\"description\":{},\"inputSchema\":{}}}",
                    safe_json(&json!(t.name)),
                    safe_json(&json!(t.description)),
                    safe_json(&t.input_schema),
                );
                if text.is_empty() {
                    return None;
                }
                Some(PromptPart {
                    label: t.name.clone(),
                    source: format!("tool/{}", t.name),
                    chars: js_len(&text) as i64,
                    tokens: estimate_tokens(js_len(&text) as i64, 3.5),
                    text: keep.then_some(text),
                })
            })
            .collect(),
        None => Vec::new(),
    }
}
