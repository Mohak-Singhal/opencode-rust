//! Reasoning variants per native package (`packages/core/src/variant.ts`).

use super::types::{ModelInfo, Variant};
use crate::json::num;
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{Value, json};

mod chat;
mod messages;
mod vendors;

use chat::{
    alibaba_chat, baseten_chat, cloudflare_ai_gateway, deepinfra_chat, deepseek_chat,
    google_interactions, google_interactions_toggle_only, moonshot_chat, open_responses,
    openai_chat, openai_compatible, openai_responses, venice_chat, vertex_chat, workers_ai_chat,
    zai_chat,
};
use messages::{
    alibaba_messages, anthropic_messages, minimax_messages, moonshot_messages, zai_messages,
};
use vendors::{
    bedrock_converse, cohere, gemini, gitlab, openrouter, sap_ai_core, vercel_chat, vercel_gateway,
    vercel_messages, vercel_responses,
};

/// `Variant.Support` (models.dev `reasoning_options`).
#[derive(Debug, Clone, PartialEq)]
pub enum Support {
    Effort { values: Option<Vec<String>> },
    Toggle,
    BudgetTokens { min: Option<f64>, max: Option<f64> },
}

impl Support {
    pub fn effort() -> Self {
        Self::Effort { values: None }
    }
    pub fn efforts(values: &[&str]) -> Self {
        Self::Effort {
            values: Some(values.iter().map(|s| s.to_string()).collect()),
        }
    }
    fn kind(&self) -> u8 {
        match self {
            Self::Effort { .. } => 0,
            Self::Toggle => 1,
            Self::BudgetTokens { .. } => 2,
        }
    }
}

type Variants = Vec<Variant>;

#[derive(Default, Clone)]
struct Overlay {
    settings: Option<Value>,
    body: Option<Value>,
}

fn settings(value: Value) -> Overlay {
    Overlay {
        settings: Some(value),
        body: None,
    }
}
fn body(value: Value) -> Overlay {
    Overlay {
        settings: None,
        body: Some(value),
    }
}

fn variant(id: &str, overlay: Overlay) -> Variant {
    let to_obj = |v: Option<Value>| v.and_then(|v| v.as_object().cloned());
    Variant {
        id: id.into(),
        settings: to_obj(overlay.settings),
        headers: None,
        body: to_obj(overlay.body),
    }
}

fn efforts(values: &[String], spell: impl Fn(&str) -> Overlay) -> Variants {
    values
        .iter()
        .map(|effort| variant(effort, spell(effort)))
        .collect()
}

fn toggle(off: Overlay, on: Overlay) -> Variants {
    vec![variant("none", off), variant("thinking", on)]
}

fn strs(values: &[&str]) -> Vec<String> {
    values.iter().map(|s| s.to_string()).collect()
}

const EFFORTS: &[&str] = &["low", "medium", "high"];
const ANTHROPIC_OUTPUT_TOKEN_MAX: f64 = 32_000.0;
const ALIBABA_THINKING_BUDGET_MAX: f64 = 64_000.0;

fn adaptive() -> Value {
    json!({"type": "adaptive", "display": "summarized"})
}

fn encrypted_reasoning() -> Value {
    json!(["reasoning.encrypted_content"])
}

/// `Variant.resolve(model, supports)`; pass `&[Support::effort()]` for the upstream default argument.
pub fn resolve(model: &ModelInfo, supports: &[Support]) -> Variants {
    let Some(protocol) = model.package.as_deref().and_then(protocol_for) else {
        return vec![];
    };
    let toggle_variants = if !supports.iter().any(|s| matches!(s, Support::Toggle)) {
        vec![]
    } else if google_interactions_toggle_only(model, supports) {
        // Toggle-only Interactions models (Gemma 4) switch thinking with levels. Budget models such as Gemini 2.5
        // do not accept "minimal" as an off switch.
        toggle(
            settings(json!({"thinkingLevel": "minimal"})),
            settings(json!({"thinkingLevel": "high", "thinkingSummaries": "auto"})),
        )
    } else {
        protocol(model, &Support::Toggle)
    };
    let effort = supports.iter().find(|s| s.kind() == 0);
    let budget = supports.iter().find(|s| s.kind() == 2);
    let main = match (effort, budget) {
        (Some(e), _) => protocol(model, e),
        (None, Some(b)) => protocol(model, b),
        (None, None) => toggle_variants.clone(),
    };
    let mut variants: Variants = toggle_variants
        .into_iter()
        .filter(|v| v.id == "none")
        .collect();
    variants.extend(main);
    let mut seen = std::collections::HashSet::new();
    variants
        .into_iter()
        .filter(|v| seen.insert(v.id.clone()))
        .collect()
}

/// `Variant.supports`: reasoning controls in models.dev v2's shape (`Config.Model.Reasoning`), where an
/// effort of `default` is the provider default rather than a variant.
pub fn supports(reasoning: &super::config::ConfigReasoning) -> Vec<Support> {
    if !reasoning.supported {
        return vec![];
    }
    let mut out = vec![];
    if reasoning.toggle == Some(true) {
        out.push(Support::Toggle);
    }
    if let Some(effort) = &reasoning.effort {
        out.push(Support::Effort {
            values: Some(
                effort
                    .iter()
                    .filter(|v| v.as_str() != "default")
                    .cloned()
                    .collect(),
            ),
        });
    }
    if let Some(budget) = &reasoning.budget {
        out.push(Support::BudgetTokens {
            min: budget.min.map(|v| v as f64),
            max: budget.max.map(|v| v as f64),
        });
    }
    out
}

/// `resolve` with the default `[{type: "effort"}]` support list.
pub fn resolve_default(model: &ModelInfo) -> Variants {
    resolve(model, &[Support::effort()])
}

fn budgets(
    model: &ModelInfo,
    min: Option<f64>,
    max: Option<f64>,
    spell: impl Fn(f64) -> Overlay,
    ceiling: Option<f64>,
) -> Variants {
    let output = model.limit.output as f64;
    let ceiling = ceiling.unwrap_or(output);
    let maximum = max
        .unwrap_or(ceiling - 1.0)
        .min(output - 1.0)
        .min(ceiling - 1.0);
    if maximum <= 0.0 {
        return vec![];
    }
    let high = min
        .unwrap_or(0.0)
        .max(((maximum + 1.0) / 2.0).floor())
        .min(maximum);
    vec![variant("high", spell(high)), variant("max", spell(maximum))]
}

fn model_id(model: &ModelInfo) -> &str {
    &model.model_id
}

struct ClaudeInfo {
    family: Option<String>,
    major: Option<f64>,
    minor: Option<f64>,
    manual: bool,
    always: bool,
}

static FAMILY_FIRST: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:claude-)?(opus|sonnet|haiku|fable|mythos)-(\d+)(?:[.-](\d+))?")
        .expect("constant regex pattern is valid")
});
static VERSION_FIRST: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)claude-(\d+)(?:[.-](\d+))?-(opus|sonnet|haiku|fable|mythos)")
        .expect("constant regex pattern is valid")
});
static GLM_VERSION: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"glm-?(\d+)(?:(?:[.-]|p)(\d+))?").expect("constant regex pattern is valid")
});
static MINIMAX_M2: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)minimax[-.]?m2(?:[.-]|$)").expect("constant regex pattern is valid")
});
static KIMI_K2: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)kimi[-.]?k2").expect("constant regex pattern is valid"));
static KIMI_K27_CODE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)kimi[-.]?k2[.-]7-code").expect("constant regex pattern is valid")
});

fn number(s: Option<&str>) -> Option<f64> {
    s.and_then(|s| s.parse::<f64>().ok())
}

fn claude_info(model: &ModelInfo) -> ClaudeInfo {
    let id = model_id(model);
    let family_first = FAMILY_FIRST.captures(id);
    let version_first = VERSION_FIRST.captures(id);
    let group = |c: &Option<regex::Captures<'_>>, i: usize| {
        c.as_ref()
            .and_then(|c| c.get(i))
            .map(|m| m.as_str().to_string())
    };
    let family = group(&family_first, 1)
        .or_else(|| group(&version_first, 3))
        .map(|f| f.to_lowercase());
    let major = number(
        group(&family_first, 2)
            .or_else(|| group(&version_first, 1))
            .as_deref(),
    );
    let minor = match group(&family_first, 3).or_else(|| group(&version_first, 2)) {
        Some(s) => number(Some(&s)),
        None => Some(0.0),
    };
    let manual = (major == Some(3.0) && minor == Some(7.0))
        || (major == Some(4.0) && minor.map(|m| m < 6.0).unwrap_or(false));
    let always = matches!(family.as_deref(), Some("fable") | Some("mythos"))
        || id.to_lowercase().contains("mythos-preview");
    ClaudeInfo {
        family,
        major,
        minor,
        manual,
        always,
    }
}

fn manual_thinking(model: &ModelInfo) -> Option<Overlay> {
    let tokens = 16_000f64.min(model.limit.output as f64 - 1.0);
    if tokens < 1024.0 {
        return None;
    }
    Some(settings(
        json!({"thinking": {"type": "enabled", "budgetTokens": num(tokens)}}),
    ))
}

type Protocol = fn(&ModelInfo, &Support) -> Variants;

/// `PROTOCOLS[package]`.
fn protocol_for(package: &str) -> Option<Protocol> {
    Some(match package {
        "@opencode/ai/providers/openai"
        | "@opencode/ai/providers/openai/responses"
        | "@opencode/ai/providers/azure"
        | "@opencode/ai/providers/azure/responses"
        | "@opencode/ai/providers/amazon-bedrock/mantle"
        | "@opencode/ai/providers/amazon-bedrock/mantle/responses"
        | "@opencode/ai/providers/alibaba/responses"
        | "@opencode/ai/providers/meta"
        | "@opencode/ai/providers/meta/responses"
        | "@opencode/ai/providers/minimax/responses"
        | "@opencode/ai/providers/moonshot/responses"
        | "@opencode/ai/providers/zai-coding-plan/responses" => openai_responses,

        "@opencode/ai/providers/openai-compatible/responses"
        | "@opencode/ai/providers/openai-compatible-responses"
        | "@opencode/ai/providers/google-vertex/responses"
        | "@opencode/ai/providers/xai"
        | "@opencode/ai/providers/digitalocean/responses"
        | "@opencode/ai/providers/openrouter/responses"
        | "@opencode/ai/providers/venice/responses" => open_responses,

        "@opencode/ai/providers/openai-compatible" => openai_compatible,
        "@opencode/ai/providers/openai/chat" => openai_chat,
        "@opencode/ai/providers/azure/chat" => openai_chat,
        "@opencode/ai/providers/amazon-bedrock/mantle/chat" => openai_chat,
        "@opencode/ai/providers/google-vertex/chat" => vertex_chat,
        "@opencode/ai/providers/alibaba" | "@opencode/ai/providers/alibaba/chat" => alibaba_chat,
        "@opencode/ai/providers/baseten" => baseten_chat,
        "@opencode/ai/providers/cerebras" => openai_chat,
        "@opencode/ai/providers/cloudflare-workers-ai" => workers_ai_chat,
        "@opencode/ai/providers/cohere/chat" => openai_chat,
        "@opencode/ai/providers/deepinfra" => deepinfra_chat,
        "@opencode/ai/providers/deepseek" => deepseek_chat,
        "@opencode/ai/providers/digitalocean" => openai_chat,
        "@opencode/ai/providers/fireworks" => openai_chat,
        "@opencode/ai/providers/groq" => openai_chat,
        "@opencode/ai/providers/meta/chat" => openai_chat,
        "@opencode/ai/providers/minimax/chat" => openai_chat,
        "@opencode/ai/providers/mistral" => openai_chat,
        "@opencode/ai/providers/google-vertex/mistral" => openai_chat,
        "@opencode/ai/providers/moonshot" | "@opencode/ai/providers/moonshot/chat" => moonshot_chat,
        "@opencode/ai/providers/togetherai" => openai_chat,
        "@opencode/ai/providers/venice" => venice_chat,
        "@opencode/ai/providers/zai"
        | "@opencode/ai/providers/zai/chat"
        | "@opencode/ai/providers/zai-coding-plan"
        | "@opencode/ai/providers/zai-coding-plan/chat" => zai_chat,

        "@opencode/ai/providers/anthropic" => anthropic_messages,
        "@opencode/ai/providers/anthropic-compatible" => anthropic_messages,
        "@opencode/ai/providers/amazon-bedrock/mantle/messages" => anthropic_messages,
        "@opencode/ai/providers/azure/messages" => anthropic_messages,
        "@opencode/ai/providers/google-vertex/messages"
        | "@opencode/ai/providers/google-vertex-messages" => anthropic_messages,
        "@opencode/ai/providers/alibaba/messages" => alibaba_messages,
        "@opencode/ai/providers/meta/messages" => anthropic_messages,
        "@opencode/ai/providers/minimax" | "@opencode/ai/providers/minimax/messages" => {
            minimax_messages
        }
        "@opencode/ai/providers/moonshot/messages" => moonshot_messages,
        "@opencode/ai/providers/zai-coding-plan/messages" => zai_messages,

        "@opencode/ai/providers/google" => gemini,
        "@opencode/ai/providers/google-vertex" => gemini,
        "@opencode/ai/providers/google-vertex/gemini" => gemini,
        "@opencode/ai/providers/google/images" => gemini,
        "@opencode/ai/providers/google-vertex/images" => gemini,
        "@opencode/ai/providers/google/interactions"
        | "@opencode/ai/providers/google-vertex/interactions" => google_interactions,

        "@opencode/ai/providers/amazon-bedrock" => bedrock_converse,
        "@opencode/ai/providers/cohere" => cohere,
        "@opencode/ai/providers/openrouter" => openrouter,

        "aisdk:venice-ai-sdk-provider" => venice_chat,
        "@opencode/ai/providers/cloudflare-ai-gateway" => cloudflare_ai_gateway,
        "@opencode/ai/providers/vercel-ai-gateway" => vercel_gateway,
        "@opencode/ai/providers/vercel-ai-gateway/chat" => vercel_chat,
        "@opencode/ai/providers/vercel-ai-gateway/messages" => vercel_messages,
        "@opencode/ai/providers/vercel-ai-gateway/responses" => vercel_responses,
        "aisdk:@ai-sdk/gateway" => vercel_gateway,
        "aisdk:@jerome-benoit/sap-ai-provider-v2" => sap_ai_core,
        "aisdk:gitlab-ai-provider" => gitlab,
        _ => return None,
    })
}

/// Parse a models.dev `reasoning_options` entry (`effort` values with `null`/`"null"` removed).
pub fn support_from_json(value: &Value) -> Option<Support> {
    let o = value.as_object()?;
    match o.get("type").and_then(Value::as_str)? {
        "effort" => {
            let values = o.get("values").and_then(Value::as_array).map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str())
                    .filter(|v| *v != "null")
                    .map(String::from)
                    .collect::<Vec<_>>()
            });
            Some(Support::Effort { values })
        }
        "toggle" => Some(Support::Toggle),
        "budget_tokens" => Some(Support::BudgetTokens {
            min: o.get("min").and_then(Value::as_f64),
            max: o.get("max").and_then(Value::as_f64),
        }),
        _ => None,
    }
}
