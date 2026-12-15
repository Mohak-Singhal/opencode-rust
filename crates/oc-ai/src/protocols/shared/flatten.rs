//! Tool flattening, tool-choice matching, breakpoints/cache-control, and
//! thinking-binding detection (split from `shared` for size).

use indexmap::IndexMap;
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;
use std::collections::HashSet;

use crate::error::AIError;
use crate::types::{
    CacheHint, ContentPart, LLMRequest, Role, ToolChoice, ToolChoiceType, ToolDefinition, ToolEntry,
};

/// `flattenTools`: namespaces → `<path>_<name>`, dedup by final name (last wins, first position).
pub fn flatten_tools(tools: &[ToolEntry]) -> Vec<ToolDefinition> {
    fn walk(tools: &[ToolEntry], path: &[String], out: &mut Vec<ToolDefinition>) {
        for tool in tools {
            match tool {
                ToolEntry::Namespace(ns) => {
                    let mut next = path.to_vec();
                    next.push(ns.name.clone());
                    walk(&ns.tools, &next, out);
                }
                ToolEntry::Tool(def) => {
                    if path.is_empty() {
                        out.push((**def).clone());
                    } else {
                        let mut renamed = (**def).clone();
                        renamed.name = path
                            .iter()
                            .cloned()
                            .chain(std::iter::once(def.name.clone()))
                            .collect::<Vec<_>>()
                            .join("_");
                        out.push(renamed);
                    }
                }
            }
        }
    }
    let mut flat = vec![];
    walk(tools, &[], &mut flat);
    let mut map: IndexMap<String, ToolDefinition> = IndexMap::new();
    for tool in flat {
        map.insert(tool.name.clone(), tool);
    }
    map.into_values().collect()
}

/// `flattenRequest`: the request as a protocol without native namespaces sees it. Mid-conversation `Message.tools`
/// markers are folded into `tools` via `tool_updates::plan` first, then tools, past calls and a forced choice all
/// use flattened names. Every adapter of such a protocol applies it before lowering (upstream's `Protocol.make` does it
/// once before `body.from`); it is a no-op on a request it already flattened.
pub fn flatten_request(request: &LLMRequest) -> LLMRequest {
    // Preserve names for historical calls even when later tool updates remove or replace them. Upstream builds the
    // declared-name set from every declaration in the request before projecting unsupported updates into the head.
    let mut all_tools = request.tools.clone();
    all_tools.extend(
        request
            .messages
            .iter()
            .filter_map(|message| message.tools.as_ref())
            .flat_map(|changes| changes.add.clone()),
    );
    let declared: HashSet<String> = flatten_tools(&all_tools)
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    let mut req = crate::tool_updates::plan(request);
    for message in &mut req.messages {
        if !matches!(message.role, Role::Assistant | Role::Tool) {
            continue;
        }
        for part in &mut message.content {
            match part {
                ContentPart::ToolCall(call) => {
                    flatten_tool_name(&mut call.name, &mut call.namespace, &declared)
                }
                ContentPart::ToolResult(result) => {
                    flatten_tool_name(&mut result.name, &mut result.namespace, &declared)
                }
                _ => {}
            }
        }
    }
    let unflattened_tools = req.tools.clone();
    req.tools = flatten_tools(&unflattened_tools)
        .into_iter()
        .map(|d| ToolEntry::Tool(Box::new(d)))
        .collect();
    req.tool_choice = flatten_tool_choice(req.tool_choice.as_ref(), &all_tools, &declared);
    req
}

/// The flattened tool definitions and the flattened request (`flattenToolRequest`, deprecated upstream in favour of
/// [`flatten_request`]).
pub fn flatten_tool_request(request: &LLMRequest) -> (Vec<ToolDefinition>, LLMRequest) {
    let flat = flatten_request(request);
    (flatten_tools(&flat.tools), flat)
}

/// `flattenToolName`: models sometimes call names no tool declares, such as a Code Mode path like `a.b.c`. Several
/// providers (OpenAI Chat Completions, Bedrock Converse) reject those characters when the call is replayed, so
/// replace them. A declared name is kept as is, so a provider that accepts it sees calls under the tool's own name.
fn flatten_tool_name(
    name: &mut String,
    namespace: &mut Option<String>,
    declared: &HashSet<String>,
) {
    let flat = match namespace.take() {
        Some(ns) => format!("{ns}_{name}"),
        None => name.clone(),
    };
    *name = if declared.contains(&flat) {
        flat
    } else {
        provider_safe_name(&flat)
    };
}

/// `name.replace(/[^a-zA-Z0-9_-]/g, "_") || "_"`, per UTF-16 code unit as in JavaScript.
pub fn provider_safe_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            out.push(c);
        } else {
            for _ in 0..c.len_utf16() {
                out.push('_');
            }
        }
    }
    if out.is_empty() { "_".into() } else { out }
}

/// `flattenToolChoice`: a forced choice names a namespaced tool by its path (`crm.lookup`); point it at the
/// flattened definition.
fn flatten_tool_choice(
    choice: Option<&ToolChoice>,
    tools: &[ToolEntry],
    declared: &HashSet<String>,
) -> Option<ToolChoice> {
    let choice = choice?;
    let Some(name) = choice
        .name
        .as_ref()
        .filter(|_| choice.kind == ToolChoiceType::Tool)
    else {
        return Some(choice.clone());
    };
    if declared.contains(name) {
        return Some(choice.clone());
    }
    fn paths(tools: &[ToolEntry], path: &[String], out: &mut Vec<(String, String)>) {
        for tool in tools {
            match tool {
                ToolEntry::Namespace(ns) => {
                    let mut next = path.to_vec();
                    next.push(ns.name.clone());
                    paths(&ns.tools, &next, out);
                }
                ToolEntry::Tool(def) if !path.is_empty() => {
                    let full: Vec<&str> = path
                        .iter()
                        .map(String::as_str)
                        .chain(std::iter::once(def.name.as_str()))
                        .collect();
                    out.push((full.join("."), full.join("_")));
                }
                ToolEntry::Tool(_) => {}
            }
        }
    }
    let mut all = vec![];
    paths(tools, &[], &mut all);
    // `new Map(entries).get(name)`: the last entry of a repeated path wins.
    match all.into_iter().rev().find(|(path, _)| path == name) {
        Some((_, flat)) => Some(ToolChoice {
            name: Some(flat),
            ..choice.clone()
        }),
        None => Some(choice.clone()),
    }
}

/// Resolved tool choice.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolChoiceMode {
    Auto,
    None,
    Required,
    Tool(String),
}

/// `matchToolChoice`.
pub fn match_tool_choice(route: &str, choice: &ToolChoice) -> Result<ToolChoiceMode, AIError> {
    Ok(match choice.kind {
        ToolChoiceType::Auto => ToolChoiceMode::Auto,
        ToolChoiceType::None => ToolChoiceMode::None,
        ToolChoiceType::Required => ToolChoiceMode::Required,
        ToolChoiceType::Tool => match choice.name.as_deref().filter(|n| !n.is_empty()) {
            Some(name) => ToolChoiceMode::Tool(name.into()),
            None => {
                return Err(AIError::invalid_request(format!(
                    "{route} tool choice requires a tool name"
                )));
            }
        },
    })
}

// ---------------------------------------------------------------------------------------------
// Cache markers (`utils/cache.ts`)
// ---------------------------------------------------------------------------------------------

/// Breakpoint budget for Anthropic-style cache markers.
#[derive(Debug, Clone)]
pub struct Breakpoints {
    pub remaining: u32,
    pub dropped: u32,
}

impl Breakpoints {
    pub fn new(cap: u32) -> Self {
        Self {
            remaining: cap,
            dropped: 0,
        }
    }
}

/// `cacheControl()`: at most 4 markers; `{type:"ephemeral", ttl?}` with the hint's lifetime as given.
#[derive(Debug, Clone)]
pub struct CacheControl {
    pub breakpoints: Breakpoints,
}

impl Default for CacheControl {
    fn default() -> Self {
        Self {
            breakpoints: Breakpoints::new(4),
        }
    }
}

impl CacheControl {
    pub fn mark(&mut self, cache: Option<&CacheHint>) -> Option<Value> {
        let cache = cache?;
        if self.breakpoints.remaining == 0 {
            return None;
        }
        self.breakpoints.remaining -= 1;
        let mut obj = serde_json::Map::new();
        obj.insert("type".into(), Value::String("ephemeral".into()));
        if let Some(ttl) = &cache.ttl {
            obj.insert("ttl".into(), Value::String(ttl.clone()));
        }
        Some(Value::Object(obj))
    }
}

// ---------------------------------------------------------------------------------------------
// Claude model detection (`utils/claude-model.ts`)
// ---------------------------------------------------------------------------------------------

pub const THINKING_BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";

#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeVersion {
    pub family: String,
    pub major: u32,
    pub minor: u32,
}

static CLAUDE_VERSION: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?:^|[./])claude-(?P<family>[a-z]+)-(?P<major>\d+)(?:[.-](?P<minor>\d{1,2}))?(?:$|[-:@])",
    )
    .expect("constant regex pattern is valid")
});

/// `claudeVersion(id)`. Note JS regex backtracking: the optional minor group may be skipped so the
/// terminator matches `-`; emulate by trying both alternatives.
pub fn claude_version(id: &str) -> Option<ClaudeVersion> {
    let lower = id.to_lowercase();
    let caps = CLAUDE_VERSION.captures(&lower)?;
    Some(ClaudeVersion {
        family: caps["family"].to_string(),
        major: caps["major"].parse().ok()?,
        minor: caps
            .name("minor")
            .and_then(|m| m.as_str().parse().ok())
            .unwrap_or(0),
    })
}

pub fn supports_thinking_block_binding(request: &LLMRequest) -> bool {
    if let Some(v) = request
        .model
        .compatibility
        .as_ref()
        .and_then(|c| c.supports_thinking_block_binding)
    {
        return v;
    }
    claude_version(&request.model.id)
        .map(|v| v.major > 5 || (v.major == 5 && v.minor >= 1))
        .unwrap_or(false)
}
