//! Session compaction (`core/session/compaction.ts`), with the token estimate (`core/util/token.ts`).
//!
//! A summary compaction sends the whole conversation plus the summary prompt to the model, so the request
//! reuses the prompt cache of the normal one, and stores the reply as a checkpoint beside the newest `keep`
//! tokens of conversation, referenced by their first message (`metadata.keepID`) and sent as text:
//!
//! ```text
//!   first:  [E1 … E8][E9 E10]                  →  [S1 + "E9 E10"]
//!   again:  [S1 + "E9 E10"][E11 … E18][E19]    →  [S2 + "E19"]      S2 covers the whole current conversation
//! ```
//!
//! Background summaries (`compaction.background`, on by default since 2.3.1): once the context comes within
//! `PRECOMPUTE_LEAD` of the ceiling, the prefix the provider just processed is summarized off the critical path and
//! held until automatic or overflow compaction, when it is swapped in instead of summarizing from scratch
//! ([`Engine::precompute`]).
//!
//! Native compaction supports OpenAI Responses streaming checkpoints where available,
//! retaining real recent user messages, with a compact endpoint otherwise.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use futures::StreamExt;
use oc_ai::catalog::ResolvedModel;
use oc_ai::error::FailureClassification;
use oc_ai::route::transport::HttpHook;
use oc_ai::types::{
    ContentPart, GenerationOptions, Message as LlmMessage, Role, SystemPart,
    ToolContent as LlmToolContent, ToolEntry, ToolResultValue,
};
use oc_ai::{AIError, ErrorKind, LLMEvent, LLMRequest};
use oc_config::schema::CompactionBuffer;
use oc_schema::Message;
use oc_schema::event::SessionEvent;
use oc_schema::message::{CompactionReason, CompactionStatus};
use oc_schema::types::{FinishReason, Metadata, ModelRef, SessionError, TokenUsage};
use oc_tools::host::JobRecovery;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::bus::Durable1;
use crate::history::is_native_compaction;
use crate::recent_text::{kept, message_to_text};
use crate::runner::{Engine, Loaded};

mod engine;
mod estimate;
mod flatten;
mod run;
mod stream;
mod subagents;

pub use engine::recent_user_messages;
pub use estimate::{
    PromptView, calculate_ceiling, estimate_message, estimate_part, estimate_prompt_view,
    estimate_request, estimate_tool, has_measured_prompt, oldest_to_drop, previous_compaction,
    summary_room, token_estimate,
};
use estimate::{
    estimate_llm_request, is_completed_compaction, js_len, json_encode, previous_summary,
};
pub use flatten::{
    Split, clip, estimate_prompt, fit_output, flatten_and_drop_oldest, flatten_message,
    split_conversation, without_tail,
};
use flatten::{costs, metadata_key};
use run::{
    AbortOnDrop, Background, Fail, Mode, Prepared, Res, Run, Streamed, failure, held_index,
    prompt_tokens, tail_limit, tail_tokens,
};
pub use run::{Precomputed, cache_lifetime};
use subagents::{collect_compaction_background, collect_compaction_subagents};

// ---------------------------------------------------------------------------------------------
// Constants (verbatim)
// ---------------------------------------------------------------------------------------------

/// After each "too long" rejection, the next attempt aims at this share of the first rejected request's size.
pub const SHRINK_STEPS: [f64; 4] = [0.85, 0.7, 0.5, 0.35];
/// The least of the window kept free for the last reply before compaction and for the summary itself.
pub const RESERVE_MIN: i64 = 16_000;
/// Share of the window kept free before automatic compaction. Above `RESERVE_MIN`, the margin between it and
/// `summary_room` absorbs a large step past the trigger, so the whole conversation still goes out unchanged and
/// reuses the cache.
pub const RESERVE_SHARE: f64 = 0.15;
/// A common window size, assumed for the compaction request when the model's window is unknown.
pub const UNKNOWN_WINDOW: i64 = 200_000;
/// A summary gets at least this much output, or the room left if less, even when the estimate margin leaves less.
pub const SUMMARY_OUTPUT_FLOOR: u64 = 32_000;
/// How far one exchange of a summary transcript is shortened, in the order the levels apply: whole; tool outputs
/// cut; tool outputs left out and tool inputs cut; only the user's text, cut; omitted.
pub const OUTPUTS_CLIPPED: usize = 1;
pub const OUTPUTS_REMOVED: usize = 2;
pub const USER_ONLY: usize = 3;
pub const OMITTED: usize = 4;
pub const TRANSCRIPT_LEVELS: [usize; 5] = [0, OUTPUTS_CLIPPED, OUTPUTS_REMOVED, USER_ONLY, OMITTED];
/// Characters kept, from the start and end, of a cut tool input, tool output, or user message.
pub const TRANSCRIPT_CLIP: usize = 2_000;
pub const IMAGE_TOKEN_ESTIMATE: u64 = 1_500;
pub const PDF_TOKEN_ESTIMATE: u64 = 2_000;
/// Default `keep` (tokens of recent conversation kept verbatim beside the summary).
pub const DEFAULT_KEEP: u64 = 15_000;
/// Tokens before the ceiling at which a background summary starts. Writing one takes 30–60 s, and in that time the
/// conversation grows by a few thousand tokens at the median but by 25k or more one time in twenty, when large file
/// reads arrive together. How far ahead to start depends on that growth, not on the window, so the lead is fixed.
pub const PRECOMPUTE_LEAD: f64 = 60_000.0;
/// Prompt caches expire this long after their last use unless the model sets `cache.ttl`.
pub const CACHE_LIFETIME: i64 = 5 * 60_000;
/// A background summary starts only while this much of the latest response's cache lifetime is left.
pub const CACHE_MARGIN: i64 = 30_000;
/// The most text a swapped-in summary keeps verbatim beside it, and the tail at which a held summary is replaced, as
/// a share of the budget. At 40%, a swapped-in context stays under about two thirds of the budget, so the next cycle
/// keeps room; a longer tail makes compaction summarize from scratch instead.
pub const PRECOMPUTED_TAIL_SHARE: f64 = 0.4;
/// Failed background summaries after which no new one starts until the next compaction.
pub const PRECOMPUTE_MAX_FAILURES: u32 = 2;

pub const SUMMARY_TEMPLATE: &str = "You MUST use this format for your response (you may omit sections that aren't applicable). Do not include the <template> tags in your response.
<template>
## Objective
- [one or two brief sentences describing what the user is trying to accomplish]

## Requirements
- [constraints, preferences, requirements, and scope boundaries stated by the user, or \"(none)\"]

## Decisions
- [decisions already made and why, or \"(none)\"]

## Work State
Break the objective into smaller goals and report which are completed, which are being worked on, and which are blocked.
### Completed
- [goals that have been completed; otherwise \"(none)\"]

### Active
- [goals currently being worked on; otherwise \"(none)\"]

### Blocked
- [anything blocking progress, and why; otherwise \"(none)\"]

## Next Move
1. [ordered list of next actions, or \"(none)\"]

## Relevant Files
List the files and directories, other than the current working directory, that another agent would need to open to continue this work. Include at most 15, most important first. Do not list every file that was read or changed. Include paths outside the current working directory when relevant. If none, write \"(none)\".
- `[file or directory path]`: [brief reason it matters]

## Important Context
- [facts the next agent cannot continue without and cannot easily find on its own; or \"(none)\"]
</template>";

pub const SUMMARY_RULES: &str = "Rules:
- Keep each section concise. Use terse, single-line bullets, not prose paragraphs or nested lists.
- Prefer short references over detailed restatement. It is fine to leave out information the next agent can recover from the code or the files listed above.
- Preserve exact file paths, symbols, commands, error strings, URLs, and identifiers.
- Carry forward only user questions or requests that remain unanswered or require further action. Do not repeat ones that newer history has answered or resolved. Preserve exact wording when carrying one forward.
- Preserve consequential workflow state, including whether changes are uncommitted, committed, pushed, under review, or merged.
- Do not mention the summary process or that context was compacted.";

pub const NUDGE: &str = "The previous response did not fill in the required summary template. Do not call tools. Return the summary as text using the exact section headings from the template.";

/// Summaries written with the previous template carry this catch-all heading.
pub const LEGACY_HEADING: &str = "## Additional Context";

/// `buildPrompt(update, legacy, jobs)`. The public two-argument helper preserves the pre-2.4.2
/// call shape for tests and embedders; runtime uses [`build_prompt_with_jobs`].
pub fn build_prompt(update: bool, legacy: bool) -> String {
    build_prompt_with_jobs(update, legacy, false)
}

pub fn build_prompt_with_jobs(update: bool, legacy: bool, jobs: bool) -> String {
    let environment = if jobs {
        "this session's ID"
    } else {
        "the session ID"
    };
    let shared = [
        format!("Summarize only what the user and the assistant said and did. Leave out instructions and setup the assistant was given rather than told by the user: repository conventions, instruction files such as AGENTS.md, and environment details like {environment}. The next agent receives current versions of all of these separately."),
        SUMMARY_TEMPLATE.to_string(),
        SUMMARY_RULES.to_string(),
        "Do not continue the task or call tools.".to_string(),
        "Return only the structured summary in the requested format. Do not include a preamble, explanation, or other commentary.".to_string(),
    ];
    let mut parts: Vec<String> = Vec::new();
    if !update {
        parts.push("You MUST summarize the conversation above into a structured summary that will be given to another agent to resume the work.".into());
        parts.extend(shared);
        return parts.join("\n\n");
    }
    parts.push(
        "Update the existing checkpoint in the conversation above into one consolidated summary."
            .into(),
    );
    if legacy {
        parts.push("The existing checkpoint was written with an earlier format that recorded far more detail than this one asks for. Rewrite it at the level of detail described below rather than carrying its detail forward. Keep its requirements, decisions, and open questions; they came from earlier conversation with the user.".into());
    }
    parts.push("Newer history always takes precedence over the existing checkpoint. Preserve previous information unless newer history clearly contradicts, supersedes, resolves, or makes it stale. If something is no longer relevant to continuing the work, you may remove it.".into());
    parts.push("Incorporate newer requirements, decisions, progress, and context. Reconcile Work State and Next Move: move completed work out of Active, remove resolved blockers and answered questions, and preserve unresolved or pending work.".into());
    let wrappers = if jobs {
        "`<conversation-checkpoint>`, `<summary>`, `<recent-context>`, `<subagents>`, or `<background-work>`"
    } else {
        "`<conversation-checkpoint>`, `<summary>`, or `<recent-context>`"
    };
    parts.push(format!("Return only the updated Markdown sections. Do not reproduce the {wrappers} wrapper tags from the previous checkpoint."));
    parts.extend(shared);
    parts.join("\n\n")
}

/// Whether a reply fills the template: some line, trimmed, equals one of the template's heading lines
/// (every template line starting with `##`, which includes the `###` sub-headings).
pub fn filled(text: &str) -> bool {
    let headings: Vec<&str> = SUMMARY_TEMPLATE
        .split('\n')
        .filter(|l| l.starts_with("##"))
        .collect();
    text.split('\n').any(|line| headings.contains(&line.trim()))
}

// ---------------------------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum Trigger {
    /// Before a step request; skipped unless due.
    Auto,
    /// The provider just rejected this context as too long.
    Overflow,
    /// `/compact`: `input_id` is the inbox item whose message shows the outcome (the runner already published
    /// `session.compaction.started` for it).
    Manual { input_id: String },
}

impl Trigger {
    fn reason(&self) -> CompactionReason {
        match self {
            Trigger::Manual { .. } => CompactionReason::Manual,
            _ => CompactionReason::Auto,
        }
    }
    fn input_id(&self) -> Option<String> {
        match self {
            Trigger::Manual { input_id } => Some(input_id.clone()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum CompactOutcome {
    /// Only `auto`/`overflow` skip: the context fits, or automatic compaction is off.
    Skipped,
    Completed,
    Failed(SessionError),
}

/// Returned (as the `anyhow` error) when the cancellation token fires during a compaction. A non-manual
/// compaction has already published `session.compaction.failed{compaction.interrupted}`.
#[derive(Debug, Clone, thiserror::Error)]
#[error("Compaction was interrupted")]
pub struct Interrupted;

/// Compaction settings (`Settings`), folded from config.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub auto: bool,
    /// Room kept free below the model's window before compacting: tokens, or a share such as `"20%"`. Unset keeps
    /// 15%, and at least 16k, free.
    pub buffer: Option<CompactionBuffer>,
    /// Tokens of recent conversation kept verbatim beside the summary.
    pub keep: u64,
    /// Background summaries (`compaction.background`, default true).
    pub background: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            auto: true,
            buffer: None,
            keep: DEFAULT_KEEP,
            background: true,
        }
    }
}

impl Settings {
    pub fn from_entries(entries: &[oc_config::schema::Entry]) -> Settings {
        let c = oc_config::fold::compaction(entries);
        Settings {
            auto: c.auto.unwrap_or(true),
            buffer: c.buffer,
            keep: c.keep.unwrap_or(DEFAULT_KEEP),
            background: c.background.unwrap_or(true),
        }
    }
}
