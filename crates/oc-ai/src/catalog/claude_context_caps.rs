//! `opencode.provider.claude-context-caps` (`packages/core/src/plugin/provider/claude-context-caps.ts`, v2.6.0).
//!
//! Claude models with a 1M window accept all of it, but every step resends the whole conversation and
//! Anthropic bills every token of it. Capping `limit.context` to `432_000` causes automatic compaction
//! (which keeps 15% free) to trigger near `367_200`, matching Anthropic's default for these models.

use super::registry::{CatalogPlugin, ModelEditor};
use super::types::Limit;

pub const PLUGIN_ID: &str = "opencode.provider.claude-context-caps";
pub const CONTEXT_CAP: i64 = 432_000;

/// Mirrors `SessionCompaction.inputWindow(model.limit)`.
fn input_window(limit: &Limit) -> i64 {
    match limit.input {
        Some(i) if i != 0 && limit.context != 0 => i.min(limit.context),
        Some(i) if i != 0 => i,
        _ => limit.context,
    }
    .max(0)
}

/// Returns the capped limit when a Claude model's input window exceeds [`CONTEXT_CAP`].
pub fn capped_limit(family: Option<&str>, limit: &Limit) -> Option<Limit> {
    if !family.is_some_and(|f| f.starts_with("claude")) || input_window(limit) <= CONTEXT_CAP {
        return None;
    }
    let mut next = limit.clone();
    next.context = CONTEXT_CAP;
    Some(next)
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ClaudeContextCaps;

impl CatalogPlugin for ClaudeContextCaps {
    fn models(&mut self, editor: &mut ModelEditor<'_>) {
        for (pid, mid) in editor.list(None) {
            let Some(limit) = editor
                .get(&pid, &mid)
                .and_then(|m| capped_limit(m.family.as_deref(), &m.limit))
            else {
                continue;
            };
            editor.update(&pid, &mid, |model| model.limit = limit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_claude_models_above_432k() {
        let limit = Limit {
            context: 1_000_000,
            input: None,
            output: 64_000,
        };
        let capped = capped_limit(Some("claude-sonnet-4"), &limit).expect("should cap");
        assert_eq!(capped.context, CONTEXT_CAP);
        assert_eq!(capped.output, 64_000);
        assert_eq!(capped.input, None);
    }

    #[test]
    fn leaves_non_claude_and_smaller_models_unchanged() {
        let big = Limit {
            context: 1_000_000,
            input: None,
            output: 64_000,
        };
        assert!(capped_limit(Some("gpt-5"), &big).is_none());
        assert!(capped_limit(None, &big).is_none());

        let small = Limit {
            context: 200_000,
            input: None,
            output: 32_000,
        };
        assert!(capped_limit(Some("claude-opus-4"), &small).is_none());

        let capped_input = Limit {
            context: 1_000_000,
            input: Some(400_000),
            output: 32_000,
        };
        assert!(capped_limit(Some("claude-sonnet-4"), &capped_input).is_none());
    }
}
