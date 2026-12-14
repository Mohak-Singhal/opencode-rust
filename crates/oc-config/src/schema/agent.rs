//! Model selection (`config/model.ts`) and agent definitions (`config/agent.ts`).

use serde::Serialize;
use serde_json::Value;

use crate::decode::{Decode, opt, opt_with, positive_int, record, req};

use super::{AgentMode, JsonRecord, Ruleset, StringRecord};

/// `Config.ModelSelection`: `provider/model[#variant]` string or explicit object; always encoded
/// as the object form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModelSelection {
    #[serde(rename = "providerID")]
    pub provider_id: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
}

fn no_hash(s: &str) -> bool {
    !s.is_empty() && !s.contains('#')
}

impl ModelSelection {
    /// Short form `/^[^/#]+\/[^#]+(?:#[^#]+)?$/u` parsed like `Model.Ref.parse`.
    pub fn parse(input: &str) -> Option<Self> {
        let slash = input.find('/')?;
        let provider = &input[..slash];
        if provider.is_empty() || provider.contains('#') {
            return None;
        }
        let rest = &input[slash + 1..];
        let (model, variant) = match rest.find('#') {
            Some(i) => (&rest[..i], Some(&rest[i + 1..])),
            None => (rest, None),
        };
        if model.is_empty() {
            return None;
        }
        if let Some(v) = variant
            && !no_hash(v)
        {
            return None;
        }
        Some(ModelSelection {
            provider_id: provider.to_string(),
            model: model.to_string(),
            variant: variant.map(str::to_string),
        })
    }
}

impl Decode for ModelSelection {
    fn decode(value: &Value) -> Option<Self> {
        if let Some(s) = value.as_str() {
            return Self::parse(s);
        }
        let o = record(value)?;
        let provider_id: String = req(o, "providerID")?;
        let model: String = req(o, "model")?;
        let variant: Option<String> = opt(o, "variant")?;
        if !no_hash(&provider_id) || provider_id.contains('/') || !no_hash(&model) {
            return None;
        }
        if let Some(v) = &variant
            && !no_hash(v)
        {
            return None;
        }
        Some(ModelSelection {
            provider_id,
            model,
            variant,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Agent (`config/agent.ts`)
// ---------------------------------------------------------------------------------------------

/// `Config.Provider.Request`
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Request {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<StringRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<JsonRecord>,
}

impl Decode for Request {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(Request {
            headers: opt(o, "headers")?,
            body: opt(o, "body")?,
        })
    }
}

/// `/^#[0-9a-fA-F]{6}$/u`
pub fn is_hex_color(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s[1..].chars().all(|c| c.is_ascii_hexdigit())
}

#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Agent {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelSelection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request: Option<Request>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<AgentMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hidden: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permissions: Option<Ruleset>,
}

/// Field names of `ConfigAgent.Info` (used by Markdown v1 detection).
pub const AGENT_FIELDS: &[&str] = &[
    "model",
    "request",
    "system",
    "description",
    "mode",
    "hidden",
    "color",
    "steps",
    "disabled",
    "permissions",
];

impl Decode for Agent {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        // An unsupported color, such as a V1 theme name, should not drop the whole agent.
        let color = o
            .get("color")
            .and_then(Value::as_str)
            .filter(|c| is_hex_color(c))
            .map(String::from);
        Some(Agent {
            model: opt(o, "model")?,
            request: opt(o, "request")?,
            system: opt(o, "system")?,
            description: opt(o, "description")?,
            mode: opt(o, "mode")?,
            hidden: opt(o, "hidden")?,
            color,
            steps: opt_with(o, "steps", positive_int)?,
            disabled: opt(o, "disabled")?,
            permissions: opt(o, "permissions")?,
        })
    }
}
