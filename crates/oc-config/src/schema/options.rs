//! Small service settings: media, tool output, watcher, enterprise, worktree and web search.

use serde::{Serialize, Serializer};
use serde_json::Value;

use crate::decode::{Decode, opt, opt_with, positive_int, record, req};

#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct MediaImage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_resize: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_width: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_height: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_base64_bytes: Option<u64>,
}

impl Decode for MediaImage {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(MediaImage {
            auto_resize: opt(o, "auto_resize")?,
            max_width: opt_with(o, "max_width", positive_int)?,
            max_height: opt_with(o, "max_height", positive_int)?,
            max_base64_bytes: opt_with(o, "max_base64_bytes", positive_int)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Media {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<MediaImage>,
}

impl Decode for Media {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(Media {
            image: opt(o, "image")?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct ToolOutput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_lines: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
}

impl Decode for ToolOutput {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(ToolOutput {
            max_lines: opt_with(o, "max_lines", positive_int)?,
            max_bytes: opt_with(o, "max_bytes", positive_int)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Watcher {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ignore: Option<Vec<String>>,
}

impl Decode for Watcher {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(Watcher {
            ignore: opt(o, "ignore")?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Enterprise {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

impl Decode for Enterprise {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(Enterprise {
            url: opt(o, "url")?,
        })
    }
}

/// `{ directory }` where directory is `Schema.Trim` + non-empty (decoded value is trimmed).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Worktree {
    pub directory: String,
}

/// JavaScript `String.prototype.trim` whitespace set.
pub fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

impl Decode for Worktree {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        let directory: String = req(o, "directory")?;
        let trimmed = js_trim(&directory);
        if trimmed.is_empty() {
            return None;
        }
        Some(Worktree {
            directory: trimmed.to_string(),
        })
    }
}

/// `false | { provider: "random" | string }`
#[derive(Debug, Clone, PartialEq)]
pub enum WebSearch {
    Disabled,
    Provider(String),
}

impl Serialize for WebSearch {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            WebSearch::Disabled => s.serialize_bool(false),
            WebSearch::Provider(p) => serde_json::json!({ "provider": p }).serialize(s),
        }
    }
}

impl Decode for WebSearch {
    fn decode(value: &Value) -> Option<Self> {
        if value == &Value::Bool(false) {
            return Some(WebSearch::Disabled);
        }
        let o = record(value)?;
        Some(WebSearch::Provider(req(o, "provider")?))
    }
}
