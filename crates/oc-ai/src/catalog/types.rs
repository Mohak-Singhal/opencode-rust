//! Catalog data model: `Provider.Info` / `Model.Info` (`packages/schema/src/{provider,model}.ts`) and the
//! overlay helpers of `packages/core/src/{provider,model}.ts`.
//!
//! Struct field order follows the upstream schema declaration order, so serialized JSON matches the
//! schema-encoded upstream output key for key.

use crate::json::Object;
use crate::types::Compatibility;
use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

mod compatibility;
mod model;
mod model_ref;
mod overlay;
mod packages;

pub use compatibility::{
    catalog_compatibility, compatibility_from_interleaved, decode_compatibility,
    provider_compatibility, supports_text,
};
pub use model::{
    Capabilities, Cost, CostCache, CostTier, Limit, ModelExperimental, ModelInfo, ModelSpeed,
    ModelStatus, ModelTime, PartialCapabilities, Variant, merge_capabilities,
};
pub use model_ref::{parse_model, parse_model_ref};
pub(crate) use overlay::omit;
pub use overlay::{
    DEFAULT_CHUNK_TIMEOUT_MS, DEFAULT_TIMEOUT_MS, PROVIDER_ONLY_KEYS, SETTINGS_KEYS, encoding,
    headers_from_value, headers_to_object, merge_headers, merge_overlay, model_settings,
    native_settings, timeout, timeouts,
};
pub use packages::{
    AISDK_PREFIX, BUILTIN_PACKAGES, CATALOG_PACKAGES, aisdk, is_aisdk, package_name,
};

/// Header overlay (`Record<string, string>`), insertion ordered.
pub type HeaderMap = IndexMap<String, String>;

pub(crate) fn ser_num<S: Serializer>(value: &f64, serializer: S) -> Result<S::Ok, S::Error> {
    crate::json::num(*value).serialize(serializer)
}

pub(crate) fn de_num<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
    let value = Value::deserialize(deserializer)?;
    value
        .as_f64()
        .ok_or_else(|| serde::de::Error::custom("expected a number"))
}

// ---------------------------------------------------------------------------------------------
// Provider.Info
// ---------------------------------------------------------------------------------------------

/// `Provider.Activation`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Activation {
    #[default]
    Auto,
    Enabled,
    Disabled,
}

/// `Provider.Info`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderInfo {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical: Option<String>,
    #[serde(
        rename = "integrationID",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub integration_id: Option<String>,
    pub name: String,
    pub activation: Activation,
    pub package: String,
    /// `Provider.Compatibility`: inherited by every model of this provider; model compatibility
    /// overrides individual fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatibility: Option<Compatibility>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<Object>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<HeaderMap>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Object>,
    /// `Provider.Info.experimental` (2.5.1): the configured identity whose token this provider sends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub experimental: Option<ProviderExperimental>,
}

/// `Provider.Info.experimental`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProviderExperimental {
    /// The configured identity whose token this provider sends, independent of `integrationID`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
}

impl ProviderInfo {
    /// `Provider.Info.empty(id)`.
    pub fn empty(id: &str) -> Self {
        Self {
            id: id.into(),
            canonical: None,
            integration_id: None,
            name: id.into(),
            activation: Activation::Auto,
            package: String::new(),
            compatibility: None,
            settings: None,
            headers: None,
            body: None,
            experimental: None,
        }
    }

    /// A provider setting (`settings[key]`).
    pub fn setting(&self, key: &str) -> Option<&Value> {
        self.settings.as_ref().and_then(|s| s.get(key))
    }

    /// `settings.baseURL` when it is a string.
    pub fn base_url(&self) -> Option<&str> {
        self.setting("baseURL").and_then(Value::as_str)
    }

    /// `settings.transport` (`"http" | "websocket"`).
    pub fn transport(&self) -> Option<&str> {
        self.setting("transport").and_then(Value::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn obj(v: Value) -> Object {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn parse_at_first_slash() {
        for (input, p, m) in [
            ("vendor/model", "vendor", "model"),
            ("vendor/team/model", "vendor", "team/model"),
            ("vendor", "vendor", ""),
            ("", "", ""),
            ("/model", "", "model"),
            ("vendor/", "vendor", ""),
            ("vendor//model/", "vendor", "/model/"),
        ] {
            assert_eq!(
                parse_model(input),
                (p.to_string(), m.to_string()),
                "{input}"
            );
        }
    }

    #[test]
    fn parse_refs() {
        let r = parse_model_ref("anthropic/claude#high").unwrap();
        assert_eq!(
            (r.provider_id.as_str(), r.id.as_str(), r.variant.as_deref()),
            ("anthropic", "claude", Some("high"))
        );
        let r = parse_model_ref("a/b/c").unwrap();
        assert_eq!(r.id, "b/c");
        assert_eq!(r.variant, None);
        for bad in ["/x", "x", "a/", "a/b#", "a/b#c#d", "a#b/c"] {
            assert_eq!(
                parse_model_ref(bad).unwrap_err(),
                format!("Invalid model reference: {bad}"),
                "{bad}"
            );
        }
    }

    #[test]
    fn overlay_and_headers() {
        let merged = merge_overlay(
            Some(&obj(json!({"a": {"x": 1}, "b": 1}))),
            Some(&obj(json!({"a": {"y": 2}, "c": 3}))),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_string(&merged).unwrap(),
            r#"{"a":{"x":1,"y":2},"b":1,"c":3}"#
        );
        let a: HeaderMap = [
            ("X-A".to_string(), "1".to_string()),
            ("b".into(), "1".into()),
        ]
        .into_iter()
        .collect();
        let b: HeaderMap = [
            ("x-a".to_string(), "2".to_string()),
            ("c".into(), "3".into()),
        ]
        .into_iter()
        .collect();
        let h = merge_headers(Some(&a), Some(&b)).unwrap();
        assert_eq!(
            h.iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>(),
            ["x-a=2", "b=1", "c=3"]
        );
    }

    #[test]
    fn native_and_model_settings() {
        let s = obj(
            json!({"apiKey":"secret","reasoningEffort":"high","chunkTimeout":1000,"compaction":{"type":"native"},"transport":"websocket"}),
        );
        assert_eq!(
            Value::Object(native_settings(&s)),
            json!({"apiKey":"secret","reasoningEffort":"high"})
        );
        let s = obj(
            json!({"timeout":60000,"chunkTimeout":30000,"transport":"websocket","compaction":{"type":"native"},"reasoningEffort":"high"}),
        );
        assert_eq!(
            Value::Object(model_settings(Some(&s)).unwrap()),
            json!({"compaction":{"type":"native"},"reasoningEffort":"high"})
        );
        // 2.3.0: the client certificate is a provider-only setting, never a provider option.
        let s = obj(json!({"apiKey":"secret","tls":{"cert":"C","key":"K"},"encoding":"gzip"}));
        assert_eq!(
            Value::Object(native_settings(&s)),
            json!({"apiKey":"secret"})
        );
        assert_eq!(
            Value::Object(model_settings(Some(&s)).unwrap()),
            json!({"apiKey":"secret","encoding":"gzip"})
        );
    }

    #[test]
    fn interleaved_compat() {
        assert_eq!(
            compatibility_from_interleaved(&json!("reasoning_text"))
                .unwrap()
                .reasoning_field
                .as_deref(),
            Some("reasoning_text")
        );
        assert_eq!(
            compatibility_from_interleaved(&json!({"field": "vendor_reasoning"}))
                .unwrap()
                .reasoning_field
                .as_deref(),
            Some("vendor_reasoning")
        );
        assert!(compatibility_from_interleaved(&json!(true)).is_none());
        assert!(compatibility_from_interleaved(&json!(false)).is_none());
    }

    #[test]
    fn default_model_json_shape() {
        let m = ModelInfo::default_for("p", "m");
        assert_eq!(
            serde_json::to_string(&m).unwrap(),
            r#"{"id":"m","modelID":"m","providerID":"p","name":"m","capabilities":{"tools":true,"input":["text","image"],"output":["text"]},"variants":[],"time":{"released":0},"cost":[],"status":"active","enabled":true,"limit":{"context":200000,"output":32000}}"#
        );
    }
}
