//! Model compatibility/capabilities/reasoning/variant/cost/limit decoding
//! (`Model.Compatibility` and friends; extracted from `provider.rs`,
//! re-exported at `schema::provider::`).

use serde::Serialize;
use serde_json::{Number, Value};

use crate::decode::{Decode, finite, int, literal, opt, opt_with, record, req, req_with};

use super::super::{
    CacheFormat, FreeformFormat, JsonRecord, MaxTokensField, StringRecord,
};
use super::VariantSettings;

/// `Model.Compatibility`
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Compatibility {
    #[serde(rename = "reasoningField", skip_serializing_if = "Option::is_none")]
    pub reasoning_field: Option<String>,
    #[serde(rename = "requireReasoning", skip_serializing_if = "Option::is_none")]
    pub require_reasoning: Option<bool>,
    #[serde(rename = "maxTokensField", skip_serializing_if = "Option::is_none")]
    pub max_tokens_field: Option<MaxTokensField>,
    #[serde(
        rename = "requireFinishReason",
        skip_serializing_if = "Option::is_none"
    )]
    pub require_finish_reason: Option<bool>,
    #[serde(
        rename = "requireAssistantAfterTool",
        skip_serializing_if = "Option::is_none"
    )]
    pub require_assistant_after_tool: Option<bool>,
    #[serde(
        rename = "supportsPromptCacheKey",
        skip_serializing_if = "Option::is_none"
    )]
    pub supports_prompt_cache_key: Option<bool>,
    /// Request usage in the stream with `stream_options.include_usage`. Defaults to true.
    #[serde(rename = "streamUsage", skip_serializing_if = "Option::is_none")]
    pub stream_usage: Option<bool>,
    /// Prompt-cache marker syntax the endpoint accepts. Overrides the route default; both send
    /// `cache_control`, and `alibaba` skips tool definitions.
    #[serde(rename = "cacheFormat", skip_serializing_if = "Option::is_none")]
    pub cache_format: Option<CacheFormat>,
    #[serde(
        rename = "supportsThinkingBlockBinding",
        skip_serializing_if = "Option::is_none"
    )]
    pub supports_thinking_block_binding: Option<bool>,
    #[serde(
        rename = "supportsEffortUpdates",
        skip_serializing_if = "Option::is_none"
    )]
    pub supports_effort_updates: Option<bool>,
}

impl Decode for Compatibility {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(Compatibility {
            reasoning_field: opt(o, "reasoningField")?,
            require_reasoning: opt(o, "requireReasoning")?,
            max_tokens_field: opt(o, "maxTokensField")?,
            require_finish_reason: opt(o, "requireFinishReason")?,
            require_assistant_after_tool: opt(o, "requireAssistantAfterTool")?,
            supports_prompt_cache_key: opt(o, "supportsPromptCacheKey")?,
            stream_usage: opt(o, "streamUsage")?,
            cache_format: opt(o, "cacheFormat")?,
            supports_thinking_block_binding: opt(o, "supportsThinkingBlockBinding")?,
            supports_effort_updates: opt(o, "supportsEffortUpdates")?,
        })
    }
}

/// `Provider.Compatibility`: provider defaults inherited by its models. Model-version features
/// (`supportsThinkingBlockBinding`, `supportsEffortUpdates`) stay model-only.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
#[serde(transparent)]
pub struct ProviderCompatibility(pub Compatibility);

impl Decode for ProviderCompatibility {
    fn decode(value: &Value) -> Option<Self> {
        let mut decoded = Compatibility::decode(value)?;
        decoded.supports_thinking_block_binding = None;
        decoded.supports_effort_updates = None;
        Some(ProviderCompatibility(decoded))
    }
}

impl Compatibility {
    /// `{ ...self, ...other }` for defined fields.
    pub fn overlay(&mut self, other: &Compatibility) {
        macro_rules! o {
            ($($f:ident),*) => {$( if other.$f.is_some() { self.$f = other.$f.clone(); } )*};
        }
        o!(
            reasoning_field,
            require_reasoning,
            max_tokens_field,
            require_finish_reason,
            require_assistant_after_tool,
            supports_prompt_cache_key,
            stream_usage,
            cache_format,
            supports_thinking_block_binding,
            supports_effort_updates
        );
    }
}

/// Partial `Model.Capabilities` (`Config.Model.Capabilities`).
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Capabilities {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<bool>,
    /// Freeform tool input formats; unset falls back to the base model's, `[]` turns freeform off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub freeform: Option<Vec<FreeformFormat>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<Vec<String>>,
    /// Whether the model accepts a sampling temperature. Unknown when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<Reasoning>,
}

impl Decode for Capabilities {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(Capabilities {
            tools: opt(o, "tools")?,
            freeform: opt(o, "freeform")?,
            input: opt(o, "input")?,
            output: opt(o, "output")?,
            temperature: opt(o, "temperature")?,
            reasoning: opt(o, "reasoning")?,
        })
    }
}

/// `Config.Model.Reasoning.budget`
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct ReasoningBudget {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<i64>,
}

impl Decode for ReasoningBudget {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(ReasoningBudget {
            min: opt_with(o, "min", int)?,
            max: opt_with(o, "max", int)?,
        })
    }
}

/// `Config.Model.Reasoning`: models.dev v2's `capabilities.reasoning`. OpenCode builds the model's
/// variants from it; no control means none.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Reasoning {
    Unsupported {
        supported: bool,
    },
    Supported {
        supported: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        toggle: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        effort: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        budget: Option<ReasoningBudget>,
    },
}

impl Decode for Reasoning {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        match o.get("supported")?.as_bool()? {
            false => Some(Reasoning::Unsupported { supported: false }),
            true => Some(Reasoning::Supported {
                supported: true,
                toggle: opt(o, "toggle")?,
                effort: opt(o, "effort")?,
                budget: opt(o, "budget")?,
            }),
        }
    }
}

/// `releaseDate`: `YYYY-MM-DD` or `YYYY-MM`.
pub(super) fn release_date(value: &Value) -> Option<String> {
    let text = value.as_str()?;
    let bytes = text.as_bytes();
    let digits = |range: std::ops::Range<usize>| bytes[range].iter().all(u8::is_ascii_digit);
    let ok = match bytes.len() {
        7 => digits(0..4) && bytes[4] == b'-' && digits(5..7),
        10 => digits(0..4) && bytes[4] == b'-' && digits(5..7) && bytes[7] == b'-' && digits(8..10),
        _ => false,
    };
    ok.then(|| text.to_string())
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Variant {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<VariantSettings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<StringRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<JsonRecord>,
}

impl Decode for Variant {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(Variant {
            id: req(o, "id")?,
            settings: opt(o, "settings")?,
            headers: opt(o, "headers")?,
            body: opt(o, "body")?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CostTier {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub size: i64,
}

impl Decode for CostTier {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        literal(o.get("type")?, &["context"])?;
        Some(CostTier {
            kind: "context",
            size: req_with(o, "size", int)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct CostCache {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read: Option<Number>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub write: Option<Number>,
}

impl Decode for CostCache {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(CostCache {
            read: opt_with(o, "read", finite)?,
            write: opt_with(o, "write", finite)?,
        })
    }
}

/// USD per 1M tokens.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Cost {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<CostTier>,
    pub input: Number,
    pub output: Number,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<CostCache>,
}

impl Decode for Cost {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(Cost {
            tier: opt(o, "tier")?,
            input: req_with(o, "input", finite)?,
            output: req_with(o, "output", finite)?,
            cache: opt(o, "cache")?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum CostSetting {
    Single(Cost),
    Tiers(Vec<Cost>),
}

impl CostSetting {
    pub fn as_slice(&self) -> &[Cost] {
        match self {
            CostSetting::Single(c) => std::slice::from_ref(c),
            CostSetting::Tiers(c) => c,
        }
    }
}

impl Decode for CostSetting {
    fn decode(value: &Value) -> Option<Self> {
        if value.is_array() {
            return Decode::decode(value).map(CostSetting::Tiers);
        }
        Cost::decode(value).map(CostSetting::Single)
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Limit {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<i64>,
}

impl Decode for Limit {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(Limit {
            context: opt_with(o, "context", int)?,
            input: opt_with(o, "input", int)?,
            output: opt_with(o, "output", int)?,
        })
    }
}
