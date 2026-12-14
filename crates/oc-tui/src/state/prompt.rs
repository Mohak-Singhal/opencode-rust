//! The prompt payload stored by history and stash: pasted text, `PromptInfo` and placeholder expansion.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PastedSource {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PastedText {
    pub text: String,
    pub source: PastedSource,
}

/// `expandPastedTextPlaceholders` (`src/prompt/part.ts`): put each pasted text back in place of its
/// `[Pasted ~N lines]` placeholder, in document order, matching literally from where the previous one ended.
pub fn expand_pasted_text_placeholders(text: &str, pasted: &[PastedText]) -> String {
    let mut parts: Vec<&PastedText> = pasted.iter().collect();
    // `toSorted` is stable.
    parts.sort_by(|a, b| {
        a.source
            .start
            .partial_cmp(&b.source.start)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut cursor = 0;
    let mut result = String::new();
    for part in parts {
        let Some(found) = text[cursor..].find(&part.source.text) else {
            continue;
        };
        let index = cursor + found;
        result.push_str(&text[cursor..index]);
        result.push_str(&part.text);
        cursor = index + part.source.text.len();
    }
    result.push_str(&text[cursor..]);
    result
}

/// `PromptInfo` (`src/prompt/history.tsx`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PromptInfo {
    pub text: String,
    #[serde(default)]
    pub files: Vec<Value>,
    #[serde(default)]
    pub agents: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<Value>>,
    pub pasted: Vec<PastedText>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

impl PromptInfo {
    pub fn empty() -> PromptInfo {
        PromptInfo {
            skills: Some(vec![]),
            ..Default::default()
        }
    }
    pub fn parse(v: &Value) -> Option<PromptInfo> {
        if !v.get("text").is_some_and(|t| t.is_string())
            || !v.get("pasted").is_some_and(|p| p.is_array())
        {
            return None;
        }
        serde_json::from_value(v.clone()).ok()
    }
}
