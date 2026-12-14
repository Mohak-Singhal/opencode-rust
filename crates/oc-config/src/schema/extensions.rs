//! Compaction tuning, custom commands, references and plugin entries.

use serde::Serialize;
use serde_json::Value;

use crate::decode::{Decode, non_negative_int, opt, opt_with, record, req};

use super::JsonRecord;
use super::agent::ModelSelection;

#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct CompactionKeep {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
}

impl Decode for CompactionKeep {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(CompactionKeep {
            tokens: opt_with(o, "tokens", non_negative_int)?,
        })
    }
}

/// `compaction.buffer`: "Room kept free below the model's context window before automatic compaction, as a share of
/// the window from "1%" to "99%", such as "20%" to compact at 80% full. A token count is also accepted."
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(untagged)]
pub enum CompactionBuffer {
    /// `Config.Compaction.Percent`: `^([1-9]\d?(\.\d+)?)%$`, kept as written.
    Percent(String),
    Tokens(u64),
}

impl CompactionBuffer {
    /// `Schema.Union([Percent, NonNegativeInt])`.
    pub fn decode(value: &Value) -> Option<Self> {
        static PERCENT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"^([1-9][0-9]?(\.[0-9]+)?)%$").expect("valid pattern")
        });
        match value {
            Value::String(s) if PERCENT.is_match(s) => Some(CompactionBuffer::Percent(s.clone())),
            _ => non_negative_int(value).map(CompactionBuffer::Tokens),
        }
    }

    /// The tokens kept free in a window of `window` tokens: a percentage is `Math.round(window * pct / 100)`.
    pub fn tokens(&self, window: i64) -> i64 {
        match self {
            CompactionBuffer::Tokens(t) => *t as i64,
            CompactionBuffer::Percent(p) => {
                let pct: f64 = p.trim_end_matches('%').parse().unwrap_or(0.0);
                (window as f64 * pct / 100.0 + 0.5).floor() as i64
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Compaction {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto: Option<bool>,
    /// Write the summary in the background as the session nears automatic compaction, so it does not wait for one
    /// (default: true). A summary that is never used still costs tokens.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep: Option<CompactionKeep>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub buffer: Option<CompactionBuffer>,
}

impl Decode for Compaction {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(Compaction {
            auto: opt(o, "auto")?,
            background: opt(o, "background")?,
            keep: opt(o, "keep")?,
            buffer: opt_with(o, "buffer", CompactionBuffer::decode)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Command {
    pub template: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelSelection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent: Option<bool>,
    /// Deprecated alias for subagent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtask: Option<bool>,
}

impl Decode for Command {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(Command {
            template: req(o, "template")?,
            description: opt(o, "description")?,
            agent: opt(o, "agent")?,
            model: opt(o, "model")?,
            subagent: opt(o, "subagent")?,
            subtask: opt(o, "subtask")?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReferenceGit {
    pub repository: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hidden: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReferenceLocal {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hidden: Option<bool>,
}

/// `string | Git | Local`
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Reference {
    Text(String),
    Git(ReferenceGit),
    Local(ReferenceLocal),
}

impl Decode for Reference {
    fn decode(value: &Value) -> Option<Self> {
        if let Some(s) = value.as_str() {
            return Some(Reference::Text(s.to_string()));
        }
        let o = record(value)?;
        let git = (|| {
            Some(ReferenceGit {
                repository: req(o, "repository")?,
                branch: opt(o, "branch")?,
                description: opt(o, "description")?,
                hidden: opt(o, "hidden")?,
            })
        })();
        if let Some(git) = git {
            return Some(Reference::Git(git));
        }
        Some(Reference::Local(ReferenceLocal {
            path: req(o, "path")?,
            description: opt(o, "description")?,
            hidden: opt(o, "hidden")?,
        }))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PluginEntry {
    pub package: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<JsonRecord>,
}

/// `string | { package, options? }`
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Plugin {
    Spec(String),
    Entry(PluginEntry),
}

impl Decode for Plugin {
    fn decode(value: &Value) -> Option<Self> {
        if let Some(s) = value.as_str() {
            return Some(Plugin::Spec(s.to_string()));
        }
        let o = record(value)?;
        Some(Plugin::Entry(PluginEntry {
            package: req(o, "package")?,
            options: opt(o, "options")?,
        }))
    }
}
