//! Code actions (`core/src/automation/code.ts`): a Code Mode program an automation runs on each trigger with no
//! model call. Since 2.4.1 (#65236) it has `fetch` too, authorized at creation like its tools.
//!
//! The tools a program calls are found statically (`tools.<path>(...)`) and authorized once at creation while the
//! user is present (permissions asked without `save`). Each run then executes under narrow `Unattended` rules: an
//! ask the rules do not settle is denied with `Permission <action> needs approval, and nobody is present to give
//! it`. A program receives `input = { state, now, runs, args, event? }` (also as globals; `event` = `{id, timestamp,
//! data}` for an event trigger) and returns nothing or
//! `{ state?, done?, send? }`.

use std::collections::HashSet;
use std::time::Duration;

use serde_json::{Map, Value, json};

use oc_codemode::codemode::{ExecResult, ExecutionLimits};
use oc_schema::types::{Effect, PermissionRule, SessionInfo};

use super::{AutomationError, Automations, Invocation, matches_author};
use crate::permission::{AssertInput, PermissionError};

pub const TIMEOUT_MS: u64 = 30_000;
const MAX_OUTPUT_BYTES: usize = 32 * 1024;

/// `CODE_LIMITS`: 30 s and 32 KB of output; no tool call cap since 2.4.1 (#65236).
pub fn code_limits() -> ExecutionLimits {
    ExecutionLimits {
        timeout_ms: Some(TIMEOUT_MS as f64),
        max_tool_calls: None,
        max_output_bytes: Some(MAX_OUTPUT_BYTES as f64),
    }
}

/// `boundedOutput(text)`: at most 32 KB of UTF-8, cut at a character and marked with `…`.
pub fn bounded_output(text: &str) -> String {
    if text.len() <= MAX_OUTPUT_BYTES {
        return text.to_string();
    }
    let mut end = MAX_OUTPUT_BYTES - "…".len();
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// v2.4.6 `fix(core): explain oversized automation return values` (#68973, `automation/code.ts:255-261`): logs can
/// be cut too, so only a value replaced by Code Mode's truncation notice means the result was lost.
pub(crate) fn oversized_value_error(value: &serde_json::Value, truncated: bool) -> Option<String> {
    let notice =
        format!("exceeds the {MAX_OUTPUT_BYTES}-byte output limit; return a smaller value]");
    (truncated && value.as_str().is_some_and(|v| v.ends_with(&notice))).then(|| {
        format!(
            "The automation's return value exceeded the {MAX_OUTPUT_BYTES}-byte output limit; return a smaller value"
        )
    })
}

/// `handoffOutput(delivery, logs?)`: keeps the delivery visible first, including when the logs use the entire byte
/// budget.
pub fn handoff_output(delivery: &str, logs: Option<&str>) -> String {
    match logs {
        None => bounded_output(delivery),
        Some(logs) => bounded_output(&format!("{delivery}\n{logs}")),
    }
}

/// Tools that must not receive an unattended grant from an automation. Shell, renames and worktrees may (2.4.1,
/// #65217): an approval for a code action covers its own program only.
pub const FORBIDDEN_TOOLS: [&str; 5] = [
    "automation.create",
    "automation.pause",
    "automation.resume",
    "automation.delete",
    "opencode.session.move",
];

/// What one run receives.
#[derive(Debug, Clone)]
pub struct RunInput {
    /// The automation running this program; passed to nested tools so they can use unattended-safe timeout behavior.
    pub automation_id: String,
    /// `msg_<automation>_<run>`: the run's tool calls get `call_<messageID>_<n>`.
    pub message_id: String,
    pub state: Value,
    pub now: i64,
    pub runs: i64,
    /// The event an event trigger fired on (`AutomationEvent.input`: `{id, timestamp, data}`).
    pub event: Option<Value>,
}

/// `{ send: { prompt, to?: { subagent, model? } }`
#[derive(Debug, Clone, PartialEq)]
pub struct Send {
    pub prompt: String,
    pub subagent: Option<String>,
    /// Optional model override for the spawned child session (`providerID/modelID#variant`).
    pub model: Option<String>,
}

/// The result of one run.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// `state` is `None` when the program left it out (the stored state is kept).
    Ok {
        state: Option<Value>,
        done: bool,
        send: Option<Send>,
        output: Option<String>,
    },
    Failed {
        error: String,
        output: Option<String>,
    },
    /// At least one statically named Code Mode tool is no longer registered after creation.
    Skipped { error: String },
}

impl Outcome {
    fn failed(error: impl Into<String>) -> Outcome {
        Outcome::Failed {
            error: error.into(),
            output: None,
        }
    }
}

mod authorize;
mod decode;
mod execute;
mod scan;

pub use self::authorize::authorize;
use self::authorize::{allow, assert_input, resolve_capabilities, scoped_rules};
pub use self::decode::decode_result;
pub use self::execute::run;
use self::scan::dedupe;
pub use self::scan::{Scanned, scan};

#[cfg(test)]
mod tests;
