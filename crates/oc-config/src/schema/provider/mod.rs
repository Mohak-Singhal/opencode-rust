//! Provider configuration (`config/provider.ts`): settings, models, capabilities, cost and limits.

use indexmap::IndexMap;
use serde::{Serialize, Serializer};
use serde_json::{Number, Value};

use crate::decode::{Decode, finite, opt, opt_with, record, req};

use super::{Encoding, JsonRecord, StringRecord, Transport};

mod compat;

use compat::release_date;
pub use compat::*;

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
    /// Company identity whose token authenticates this provider instead of its own key (2.5.1).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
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
            identity: opt(o, "identity")?,
            settings: opt(o, "settings")?,
            headers: opt(o, "headers")?,
            body: opt(o, "body")?,
            models: opt(o, "models")?,
        })
    }
}
