//! Provider configuration (`config/provider.ts`): settings, models, capabilities, cost and limits.

use indexmap::IndexMap;
use serde::{Serialize, Serializer};
use serde_json::{Number, Value};

use crate::decode::{Decode, finite, int, literal, opt, opt_with, record, req, req_with};

use super::{
    CacheFormat, Encoding, FreeformFormat, JsonRecord, MaxTokensField, StringRecord, Transport,
};

/// `Provider.Compaction`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ProviderCompaction {
    Summary,
    Native,
}

impl Decode for ProviderCompaction {
    fn decode(value: &Value) -> Option<Self> {
        match record(value)?.get("type")?.as_str()? {
            "summary" => Some(ProviderCompaction::Summary),
            "native" => Some(ProviderCompaction::Native),
            _ => None,
        }
    }
}

/// `number | false`
#[derive(Debug, Clone, PartialEq)]
pub enum TimeoutSetting {
    Disabled,
    Millis(Number),
}

impl Serialize for TimeoutSetting {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            TimeoutSetting::Disabled => s.serialize_bool(false),
            TimeoutSetting::Millis(n) => n.serialize(s),
        }
    }
}

impl Decode for TimeoutSetting {
    fn decode(value: &Value) -> Option<Self> {
        if value == &Value::Bool(false) {
            return Some(TimeoutSetting::Disabled);
        }
        finite(value).map(TimeoutSetting::Millis)
    }
}

/// `Config.Provider.Settings` (struct with JSON rest).
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Settings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<TimeoutSetting>,
    #[serde(rename = "headerTimeout", skip_serializing_if = "Option::is_none")]
    pub header_timeout: Option<TimeoutSetting>,
    #[serde(rename = "chunkTimeout", skip_serializing_if = "Option::is_none")]
    pub chunk_timeout: Option<TimeoutSetting>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compaction: Option<ProviderCompaction>,
    /// Prompt-cache settings (`Provider.Cache`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<Cache>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transport: Option<Transport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoding: Option<Encoding>,
    /// Client certificate for gateways that require mutual TLS (`Provider.Tls`). Accepted and echoed; never a
    /// provider option.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls: Option<Tls>,
    #[serde(flatten)]
    pub rest: JsonRecord,
}

/// `Provider.Tls`: client certificate for gateways that require mutual TLS. Values are PEM text; use `{file:...}`
/// to read a file.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Tls {
    /// PEM client certificate, usually `{file:/path/to/client.pem}`.
    pub cert: String,
    /// PEM private key, usually `{file:/path/to/client.key}`.
    pub key: String,
    /// Passphrase for an encrypted private key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub passphrase: Option<String>,
}

impl Decode for Tls {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(Tls {
            cert: req(o, "cert")?,
            key: req(o, "key")?,
            passphrase: opt(o, "passphrase")?,
        })
    }
}

/// `Provider.Cache`: `ttl` is sent to the provider as given; each provider accepts its own set.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Cache {
    /// Prompt-cache lifetime such as "5m", "30m", "1h" or "24h" (`Provider.CacheTTL`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>,
    /// Keep-alive requests for this provider's or model's sessions; overrides the top-level `warming` (2.2.7; read
    /// by the warming plugin, `oc_core::warming`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warming: Option<CacheWarming>,
}

/// `Provider.CacheWarming`: `boolean | {interval?: "auto" | string, duration?: string}`; settings hold JSON, so the
/// durations stay strings.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum CacheWarming {
    Enabled(bool),
    Settings {
        #[serde(skip_serializing_if = "Option::is_none")]
        interval: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        duration: Option<String>,
    },
}

impl Decode for CacheWarming {
    fn decode(value: &Value) -> Option<Self> {
        if let Some(b) = value.as_bool() {
            return Some(CacheWarming::Enabled(b));
        }
        let o = record(value)?;
        Some(CacheWarming::Settings {
            interval: opt(o, "interval")?,
            duration: opt(o, "duration")?,
        })
    }
}

/// `Provider.CacheTTL`: `^\d+(ms|s|m|h|d)$`.
fn cache_ttl(value: &Value) -> Option<String> {
    let s = value.as_str()?;
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    (digits > 0 && matches!(&s[digits..], "ms" | "s" | "m" | "h" | "d")).then(|| s.to_string())
}

impl Decode for Cache {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(Cache {
            ttl: opt_with(o, "ttl", cache_ttl)?,
            warming: opt(o, "warming")?,
        })
    }
}

const SETTINGS_FIELDS: &[&str] = &[
    "timeout",
    "headerTimeout",
    "chunkTimeout",
    "compaction",
    "cache",
    "transport",
    "encoding",
    "tls",
];

fn rest_of(o: &crate::decode::Object, known: &[&str]) -> JsonRecord {
    o.iter()
        .filter(|(k, _)| !known.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

impl Decode for Settings {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(Settings {
            timeout: opt(o, "timeout")?,
            header_timeout: opt(o, "headerTimeout")?,
            chunk_timeout: opt(o, "chunkTimeout")?,
            compaction: opt(o, "compaction")?,
            cache: opt(o, "cache")?,
            transport: opt(o, "transport")?,
            encoding: opt(o, "encoding")?,
            tls: opt(o, "tls")?,
            rest: rest_of(o, SETTINGS_FIELDS),
        })
    }
}

/// `Config.Model.Settings`
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct ModelSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compaction: Option<ProviderCompaction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<Cache>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoding: Option<Encoding>,
    #[serde(flatten)]
    pub rest: JsonRecord,
}

impl Decode for ModelSettings {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(ModelSettings {
            compaction: opt(o, "compaction")?,
            cache: opt(o, "cache")?,
            encoding: opt(o, "encoding")?,
            rest: rest_of(o, &["compaction", "cache", "encoding"]),
        })
    }
}

/// `Config.Model.VariantSettings`: model settings without `cache` (the prompt cache belongs to the model, so a
/// variant can't change it; a `cache` key is just another provider option).
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct VariantSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compaction: Option<ProviderCompaction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoding: Option<Encoding>,
    #[serde(flatten)]
    pub rest: JsonRecord,
}

impl Decode for VariantSettings {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(VariantSettings {
            compaction: opt(o, "compaction")?,
            encoding: opt(o, "encoding")?,
            rest: rest_of(o, &["compaction", "encoding"]),
        })
    }
}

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
fn release_date(value: &Value) -> Option<String> {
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

/// `Config.Model`
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct ProviderModel {
    #[serde(rename = "modelID", skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// `Model.Type`: `chat`, `decision`, `image`, `video` or any other string; unset means chat.
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Release date as YYYY-MM-DD or YYYY-MM
    #[serde(rename = "releaseDate", skip_serializing_if = "Option::is_none")]
    pub release_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compatibility: Option<Compatibility>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<ModelSettings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<StringRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<JsonRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Capabilities>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variants: Option<Vec<Variant>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost: Option<CostSetting>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<Limit>,
}

impl Decode for ProviderModel {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(ProviderModel {
            model_id: opt(o, "modelID")?,
            kind: opt(o, "type")?,
            family: opt(o, "family")?,
            name: opt(o, "name")?,
            release_date: opt_with(o, "releaseDate", release_date)?,
            compatibility: opt(o, "compatibility")?,
            package: opt(o, "package")?,
            settings: opt(o, "settings")?,
            headers: opt(o, "headers")?,
            body: opt(o, "body")?,
            capabilities: opt(o, "capabilities")?,
            variants: opt(o, "variants")?,
            cost: opt(o, "cost")?,
            disabled: opt(o, "disabled")?,
            limit: opt(o, "limit")?,
        })
    }
}

/// `Config.Provider`
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Provider {
    /// Provider ID to inherit the catalog definition from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canonical: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// Defaults for every model of this provider; model compatibility overrides individual fields.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compatibility: Option<ProviderCompatibility>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<Settings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<StringRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<JsonRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub models: Option<IndexMap<String, ProviderModel>>,
}

impl Decode for Provider {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(Provider {
            canonical: opt(o, "canonical")?,
            name: opt(o, "name")?,
            env: opt(o, "env")?,
            package: opt(o, "package")?,
            compatibility: opt(o, "compatibility")?,
            settings: opt(o, "settings")?,
            headers: opt(o, "headers")?,
            body: opt(o, "body")?,
            models: opt(o, "models")?,
        })
    }
}
