//! Formatter and LSP server configuration.

use indexmap::IndexMap;
use serde::{Serialize, Serializer};
use serde_json::Value;

use crate::decode::{Decode, opt, record, req};

use super::{JsonRecord, StringRecord};

#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct FormatterEntry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment: Option<StringRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extensions: Option<Vec<String>>,
}

impl Decode for FormatterEntry {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(FormatterEntry {
            disabled: opt(o, "disabled")?,
            command: opt(o, "command")?,
            environment: opt(o, "environment")?,
            extensions: opt(o, "extensions")?,
        })
    }
}

/// `boolean | Record<string, FormatterEntry>`
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Formatter {
    Enabled(bool),
    Entries(IndexMap<String, FormatterEntry>),
}

impl Decode for Formatter {
    fn decode(value: &Value) -> Option<Self> {
        if let Some(b) = value.as_bool() {
            return Some(Formatter::Enabled(b));
        }
        Decode::decode(value).map(Formatter::Entries)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LspServer {
    pub command: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extensions: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<StringRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub initialization: Option<JsonRecord>,
}

/// `{ disabled: true } | Server`
#[derive(Debug, Clone, PartialEq)]
pub enum LspEntry {
    Disabled,
    Server(LspServer),
}

impl Serialize for LspEntry {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            LspEntry::Disabled => serde_json::json!({ "disabled": true }).serialize(s),
            LspEntry::Server(server) => server.serialize(s),
        }
    }
}

impl Decode for LspEntry {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        if o.get("disabled") == Some(&Value::Bool(true)) {
            return Some(LspEntry::Disabled);
        }
        Some(LspEntry::Server(LspServer {
            command: req(o, "command")?,
            extensions: opt(o, "extensions")?,
            disabled: opt(o, "disabled")?,
            env: opt(o, "env")?,
            initialization: opt(o, "initialization")?,
        }))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Lsp {
    Enabled(bool),
    Entries(IndexMap<String, LspEntry>),
}

impl Decode for Lsp {
    fn decode(value: &Value) -> Option<Self> {
        if let Some(b) = value.as_bool() {
            return Some(Lsp::Enabled(b));
        }
        Decode::decode(value).map(Lsp::Entries)
    }
}
