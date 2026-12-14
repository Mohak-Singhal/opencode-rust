//! Cache policy (`cache-policy.ts`): policy selection and cache-breakpoint placement on tools and messages.

use super::effort_update;
use crate::types::{
    CacheHint, CacheMessages, CachePolicy, CachePolicyObject, ContentPart, LLMRequest, Message,
    Role, ToolEntry,
};
use serde_json::Value;

const RESPECTS_INLINE_HINTS: &[&str] = &[
    "alibaba-chat",
    "alibaba-messages",
    "anthropic-messages",
    "anthropic-compatible-messages",
    "bedrock-mantle-messages",
    "cloudflare-ai-gateway-messages",
    "google-vertex-messages",
    "meta-messages",
    "minimax-messages",
    "moonshot-messages",
    "vercel-ai-gateway-messages",
    "zai-coding-messages",
    "bedrock-converse",
    "openrouter",
    "digitalocean",
];
const BREAKPOINT_CAP: i64 = 4;

fn auto_policy() -> CachePolicyObject {
    CachePolicyObject {
        tools: Some(true),
        system: Some(true),
        messages: Some(CacheMessages::Tail { tail: 1 }),
        ttl: None,
    }
}
fn qwen_policy() -> CachePolicyObject {
    CachePolicyObject {
        tools: None,
        system: Some(true),
        messages: Some(CacheMessages::Tail { tail: 1 }),
        ttl: None,
    }
}

/// `isAuto`: unset, `"auto"`, or an object that chooses no placement (such as `{ttl}`).
fn is_auto_policy(policy: Option<&CachePolicy>) -> bool {
    match policy {
        None => true,
        Some(CachePolicy::Mode(m)) => m == "auto",
        Some(CachePolicy::Object(o)) => {
            o.tools.is_none() && o.system.is_none() && o.messages.is_none()
        }
    }
}

/// `resolve`: `"none"` places nothing, an object that chooses placements is taken as is, anything else is auto.
fn resolve_policy(policy: Option<&CachePolicy>) -> CachePolicyObject {
    match policy {
        Some(CachePolicy::Mode(m)) if m == "none" => CachePolicyObject::default(),
        Some(CachePolicy::Object(o)) if !is_auto_policy(policy) => o.clone(),
        _ => auto_policy(),
    }
}

/// `requestTTL`: the requested cache lifetime, for routes that send it as a request-level option instead of on
/// markers.
pub fn request_ttl(request: &LLMRequest) -> Option<&str> {
    match request.cache.as_ref()? {
        CachePolicy::Object(o) => o.ttl.as_deref(),
        CachePolicy::Mode(_) => None,
    }
}

/// `placesMarkers`: whether the cache policy places inline markers, which then carry the requested lifetime.
pub fn places_markers(request: &LLMRequest) -> bool {
    let policy = select_policy(request);
    policy.tools.unwrap_or(false) || policy.system.unwrap_or(false) || policy.messages.is_some()
}

/// `Cache.openAIRequestTTL`: OpenAI's request-level lifetime. `prompt_cache_retention` takes only `"24h"` and is
/// the only control before GPT-5.6; every other lifetime goes to `prompt_cache_options.ttl`, which GPT-5.6+, Kimi
/// and DeepInfra read.
pub fn openai_request_ttl(ttl: Option<&str>) -> Option<(&'static str, Value)> {
    match ttl? {
        "24h" => Some(("prompt_cache_retention", Value::String("24h".into()))),
        ttl => Some(("prompt_cache_options", serde_json::json!({"ttl": ttl}))),
    }
}

fn gateway_policy(model_id: &str) -> CachePolicyObject {
    let id = model_id.strip_prefix('~').unwrap_or(model_id);
    if id.starts_with("anthropic/") {
        auto_policy()
    } else if id.starts_with("qwen/") || id.starts_with("alibaba/qwen") {
        qwen_policy()
    } else {
        CachePolicyObject::default()
    }
}

fn count_tool_hints(tools: &[ToolEntry]) -> i64 {
    tools
        .iter()
        .map(|t| match t {
            ToolEntry::Tool(d) => d.cache.is_some() as i64,
            ToolEntry::Namespace(n) => count_tool_hints(&n.tools),
        })
        .sum()
}

fn mark_last_tool(tools: &mut [ToolEntry], hint: &CacheHint, budget: &mut i64) {
    let Some(target) = tools.last_mut() else {
        return;
    };
    match target {
        ToolEntry::Namespace(ns) => mark_last_tool(&mut ns.tools, hint, budget),
        ToolEntry::Tool(def) => {
            if def.cache.is_some() || *budget == 0 {
                return;
            }
            *budget -= 1;
            def.cache = Some(hint.clone());
        }
    }
}

/// Compaction and effort parts never carry a cache breakpoint.
fn is_cacheable_part(part: &ContentPart) -> bool {
    !matches!(part, ContentPart::Compaction(_) | ContentPart::Effort(_))
}

/// Mark the last text part of `messages[index]`. If no text part exists, mark the last cacheable
/// content part: that's the breakpoint position in tool-result-only messages too.
fn mark_message_at(
    messages: &mut [Message],
    index: Option<usize>,
    hint: &CacheHint,
    budget: &mut i64,
) {
    let Some(index) = index else { return };
    let Some(target) = messages.get_mut(index) else {
        return;
    };
    if target.content.is_empty() {
        return;
    }
    let mark_at = match target
        .content
        .iter()
        .rposition(|p| matches!(p, ContentPart::Text(_)))
    {
        Some(i) => i,
        None => match target.content.iter().rposition(is_cacheable_part) {
            Some(i) => i,
            None => return,
        },
    };
    let existing = &target.content[mark_at];
    if !is_cacheable_part(existing) || existing.cache().is_some() || *budget == 0 {
        return;
    }
    *budget -= 1;
    target.content[mark_at].set_cache(hint.clone());
}

/// `selectPolicy`: a declared cache format overrides the route allowlist and its model-ID heuristics.
fn select_policy(request: &LLMRequest) -> CachePolicyObject {
    let format = request.compat().cache_format.clone();
    let route = request.model.route.id.as_str();
    let auto = is_auto_policy(request.cache.as_ref());
    match format.as_deref() {
        Some("alibaba") => {
            return if auto {
                qwen_policy()
            } else {
                CachePolicyObject {
                    tools: Some(false),
                    ..resolve_policy(request.cache.as_ref())
                }
            };
        }
        Some("anthropic") => return resolve_policy(request.cache.as_ref()),
        _ => {}
    }
    if !RESPECTS_INLINE_HINTS.contains(&route) {
        return CachePolicyObject::default();
    }
    if !auto {
        return resolve_policy(request.cache.as_ref());
    }
    if route == "openrouter" || route == "vercel-ai-gateway-messages" {
        return gateway_policy(&request.model.id);
    }
    if route == "alibaba-chat" {
        return if request.model.id.to_lowercase().starts_with("qwen") {
            qwen_policy()
        } else {
            CachePolicyObject::default()
        };
    }
    auto_policy()
}

/// `applyCachePolicy`.
pub fn apply_cache_policy(request: &mut LLMRequest) {
    let policy = select_policy(request);
    if !policy.tools.unwrap_or(false)
        && !policy.system.unwrap_or(false)
        && policy.messages.is_none()
    {
        return;
    }
    let hint = CacheHint::with_ttl(request_ttl(request).map(String::from));
    let existing = count_tool_hints(&request.tools)
        + request.system.iter().filter(|p| p.cache.is_some()).count() as i64
        + request
            .messages
            .iter()
            .flat_map(|m| m.content.iter())
            .filter(|p| is_cacheable_part(p) && p.cache().is_some())
            .count() as i64;
    let mut budget = (BREAKPOINT_CAP - existing).max(0);
    if policy.tools.unwrap_or(false) {
        mark_last_tool(&mut request.tools, &hint, &mut budget);
    }
    if policy.system.unwrap_or(false) && !request.system.is_empty() {
        let last = request.system.len() - 1;
        for (index, part) in request.system.iter_mut().enumerate() {
            if (index != 0 && index != last) || part.cache.is_some() || budget == 0 {
                continue;
            }
            budget -= 1;
            part.cache = Some(hint.clone());
        }
    }
    if let Some(strategy) = &policy.messages {
        let messages = &mut request.messages;
        if messages.is_empty() {
            return;
        }
        match strategy {
            CacheMessages::Named(name) if name == "latest-user-message" => {
                let idx = messages.iter().rposition(|m| m.role == Role::User);
                mark_message_at(messages, idx, &hint, &mut budget);
            }
            CacheMessages::Named(name) if name == "latest-assistant" => {
                let idx = messages.iter().rposition(|m| m.role == Role::Assistant);
                mark_message_at(messages, idx, &hint, &mut budget);
            }
            CacheMessages::Named(_) => {}
            CacheMessages::Tail { tail } => {
                let mut start = messages.len();
                let mut remaining = *tail;
                while remaining > 0 && start > 0 {
                    start -= 1;
                    if effort_update(&messages[start]).is_none() {
                        remaining -= 1;
                    }
                }
                for i in start..messages.len() {
                    if effort_update(&messages[i]).is_none() {
                        mark_message_at(messages, Some(i), &hint, &mut budget);
                    }
                }
            }
        }
    }
}
