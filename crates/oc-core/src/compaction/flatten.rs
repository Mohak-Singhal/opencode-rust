//! Splitting a conversation, flattening messages into a transcript, and fitting the summary output.

use oc_ai::LLMRequest;
use oc_ai::catalog::ResolvedModel;
use oc_ai::types::{
    ContentPart, Message as LlmMessage, Role, ToolContent as LlmToolContent, ToolEntry,
    ToolResultValue,
};
use oc_schema::Message;
use oc_schema::types::ModelRef;
use serde_json::Value;

use super::{
    OMITTED, OUTPUTS_CLIPPED, OUTPUTS_REMOVED, SUMMARY_OUTPUT_FLOOR, TRANSCRIPT_CLIP,
    TRANSCRIPT_LEVELS, USER_ONLY,
};
use crate::compaction::estimate::{
    PromptView, estimate_llm_request, estimate_prompt_view, estimate_request, js_len, json_encode,
    oldest_to_drop, previous_compaction, token_estimate,
};
use crate::recent_text::{kept, message_to_text};
use crate::runner::Loaded;
use crate::session::history::is_native_compaction;

pub(super) fn serialize_llm_tool_content(content: &[LlmToolContent]) -> String {
    content
        .iter()
        .map(|item| match item {
            LlmToolContent::Text { text } => text.clone(),
            LlmToolContent::File { mime, name, .. } => match name {
                None => format!("[Attached {mime}]"),
                Some(n) => format!("[Attached {mime}: {n}]"),
            },
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `splitConversation`: the newest messages within `keep` tokens, from `keep_id` on, are kept verbatim beside
/// the summary.
#[derive(Debug, Clone, PartialEq)]
pub struct Split {
    pub keep_id: Option<String>,
}

pub(super) struct Entry {
    pub(super) index: usize,
    pub(super) text: String,
    pub(super) user: bool,
}

/// `None` when there is nothing to compact.
pub fn split_conversation(messages: &[Message], keep: u64) -> Option<Split> {
    let entries: Vec<Entry> = messages
        .iter()
        .enumerate()
        .filter_map(|(index, m)| {
            let text = message_to_text(m);
            (!text.is_empty()).then_some(Entry {
                index,
                text,
                user: matches!(m, Message::User { .. }),
            })
        })
        .collect();
    if entries.is_empty() {
        return None;
    }
    let previous_recent = previous_compaction(messages).is_some_and(|p| !kept(p).is_empty());
    let first = entries.get(recent_start(&entries, keep, previous_recent));
    Some(Split {
        keep_id: first.map(|e| messages[e.index].id().to_string()),
    })
}

pub(super) fn recent_start(entries: &[Entry], keep: u64, previous_recent: bool) -> usize {
    // The tail is sent as text and each message carries its own tool calls and results, so it can start at any
    // message. One token more per message covers the separator between them and rounding, so the joined text stays
    // within `keep`. A newest message larger than `keep` on its own is summarized with the rest.
    let start = oldest_to_drop(entries, |e| token_estimate(&e.text) + 1, keep as i64);
    if start > 0 {
        return start;
    }
    // Everything fits. Keep only the latest exchange rather than duplicating the whole conversation beside the summary.
    if let Some(l) = entries.iter().rposition(|e| e.user).filter(|l| *l > 0) {
        return l;
    }
    // One exchange, nothing older. Summarize it all and keep nothing, unless a previous summary already
    // kept recent text, in which case keep everything and summarize only the summary before it.
    if previous_recent { 0 } else { entries.len() }
}

/// `withoutTail`: the request without the retained tail, which starts at the message with ID `from`.
pub fn without_tail(request: &LLMRequest, from: Option<&str>) -> LLMRequest {
    let index = from.and_then(|from| {
        request
            .messages
            .iter()
            .position(|m| m.id.as_deref() == Some(from))
    });
    let mut out = request.clone();
    if let Some(index) = index {
        out.messages.truncate(index);
    }
    out
}

/// `clip`: `value` cut to `TRANSCRIPT_CLIP` characters from its start and end, never splitting a surrogate pair.
pub fn clip(value: &str) -> String {
    if js_len(value) <= TRANSCRIPT_CLIP {
        return value.to_string();
    }
    let chars: Vec<char> = value.chars().collect();
    if chars.len() <= TRANSCRIPT_CLIP {
        return value.to_string();
    }
    let half = TRANSCRIPT_CLIP / 2;
    let omitted = chars.len() - TRANSCRIPT_CLIP;
    let head: String = chars[..half].iter().collect();
    let tail: String = chars[chars.len() - half..].iter().collect();
    format!("{head}\n[… {omitted} characters omitted …]\n{tail}")
}

/// `flattenMessage(message, level)`: one request message as transcript lines at a shortening level. Empty for
/// what that level leaves out.
pub fn flatten_message(message: &LlmMessage, level: usize) -> String {
    if message.role == Role::System || level == OMITTED {
        return String::new();
    }
    if level >= USER_ONLY && message.role != Role::User {
        return String::new();
    }
    message
        .content
        .iter()
        .filter_map(|part| match part {
            ContentPart::Text(t) => {
                if t.text.is_empty() {
                    return None;
                }
                let text = if level >= USER_ONLY {
                    clip(&t.text)
                } else {
                    t.text.clone()
                };
                Some(format!(
                    "[{}]: {text}",
                    if message.role == Role::User {
                        "User"
                    } else {
                        "Assistant"
                    }
                ))
            }
            _ if level >= USER_ONLY => None,
            ContentPart::Media(m) => Some(format!("[{} omitted]", m.media.media_type())),
            ContentPart::ToolCall(c) => {
                let input = json_encode(&c.input);
                Some(format!(
                    "[Assistant tool call]: {}({})",
                    c.name,
                    if level >= OUTPUTS_REMOVED {
                        clip(&input)
                    } else {
                        input
                    }
                ))
            }
            ContentPart::ToolResult(r) => {
                let label = if matches!(r.result, ToolResultValue::Error(_)) {
                    "Tool error"
                } else {
                    "Tool result"
                };
                if level >= OUTPUTS_REMOVED {
                    return Some(format!("[{label} omitted]"));
                }
                let output = match &r.result {
                    ToolResultValue::Content(items) => serialize_llm_tool_content(items),
                    ToolResultValue::Json(v)
                    | ToolResultValue::Text(v)
                    | ToolResultValue::Error(v) => match v {
                        Value::String(s) => s.clone(),
                        other => json_encode(other),
                    },
                };
                Some(format!(
                    "[{label}]: {}",
                    if level >= OUTPUTS_CLIPPED {
                        clip(&output)
                    } else {
                        output
                    }
                ))
            }
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn note(omitted: usize) -> String {
    if omitted == 0 {
        String::new()
    } else {
        format!(
            "[{omitted} older {} omitted]\n\n",
            if omitted == 1 {
                "exchange"
            } else {
                "exchanges"
            }
        )
    }
}

/// `flattenAndDropOldest(request, context, target)`: history that has to change is sent as text:
/// `[previous compaction][transcript]`, the conversation since that compaction as one text message. A previous
/// summary always stays in front, while its verbatim recent part becomes the oldest transcript entry; a previous
/// native window stays exactly as the provider made it. The transcript has no tool definitions and leaves out
/// reasoning, media, and instruction updates.
///
/// When the whole transcript does not fit `target` (`None` = +∞), exchanges are shortened oldest first, one level
/// at a time (see [`flatten_message`]): every exchange reaches a level before any reaches the next, and whole
/// exchanges are omitted only as a last resort. The newest exchange is never omitted; `None` when the transcript
/// cannot fit even so.
pub fn flatten_and_drop_oldest(
    request: &LLMRequest,
    messages: &[Message],
    model: &ModelRef,
    target: Option<i64>,
) -> Option<LLMRequest> {
    let previous = previous_compaction(messages);
    let end = request
        .messages
        .iter()
        .rposition(|m| {
            (previous.is_some() && m.id.as_deref() == previous.map(Message::id))
                || m.content
                    .iter()
                    .any(|p| matches!(p, ContentPart::Compaction(_)))
        })
        .map(|i| i + 1)
        .unwrap_or(0);
    let summary = previous.filter(|p| !is_native_compaction(p));
    // The previous summary is rebuilt from storage with its recent part removed.
    let lead: Vec<LlmMessage> = match summary {
        Some(Message::Compaction(c)) => {
            let mut c = c.clone();
            c.metadata
                .get_or_insert_with(Default::default)
                .insert("recent".into(), Value::String(String::new()));
            crate::lower::to_llm_messages(&[Message::Compaction(c)], model, None)
        }
        _ => request.messages[..end].to_vec(),
    };
    let recent = summary.map(kept).unwrap_or("");

    // A user message and everything after it, up to the next one, is one exchange. Each is rendered at every
    // level once. The previous summary's recent part is already shortened text: whole until it is omitted.
    let mut exchanges: Vec<[String; 5]> = Vec::new();
    if !recent.is_empty() {
        exchanges.push(TRANSCRIPT_LEVELS.map(|level| {
            if level == OMITTED {
                String::new()
            } else {
                recent.to_string()
            }
        }));
    }
    let mut groups: Vec<Vec<&LlmMessage>> = Vec::new();
    for message in &request.messages[end..] {
        match groups.last_mut() {
            Some(group) if message.role != Role::User => group.push(message),
            _ => groups.push(vec![message]),
        }
    }
    for group in groups {
        let renders = TRANSCRIPT_LEVELS.map(|level| {
            group
                .iter()
                .map(|m| flatten_message(m, level))
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        });
        if !renders[0].is_empty() {
            exchanges.push(renders);
        }
    }
    if exchanges.is_empty() {
        return None;
    }
    let size = |text: &str| -> i64 {
        if text.is_empty() {
            0
        } else {
            token_estimate(text) as i64 + 1
        }
    };
    // Room for the longest possible note is set aside before choosing what to keep.
    let room = target.map(|t| {
        t - estimate_request(&request.system, &[], &lead) as i64
            - token_estimate(&note(exchanges.len())) as i64
    });
    let over = |total: i64| room.is_some_and(|room| total > room);

    let mut levels = vec![0usize; exchanges.len()];
    let mut total: i64 = exchanges.iter().map(|r| size(&r[0])).sum();
    let newest = exchanges.len() - 1;
    for &level in &TRANSCRIPT_LEVELS[1..] {
        let mut index = 0;
        while index < exchanges.len() && over(total) {
            // The newest exchange is what the summary most needs; it is shortened but never left out.
            if !(index == newest && exchanges[index][level].is_empty()) {
                total += size(&exchanges[index][level]) - size(&exchanges[index][levels[index]]);
                levels[index] = level;
            }
            index += 1;
        }
    }
    if over(total) {
        return None;
    }
    // Includes exchanges with no user text, which are already gone at `USER_ONLY`.
    let omitted = levels
        .iter()
        .enumerate()
        .filter(|(i, level)| exchanges[*i][**level].is_empty())
        .count();
    let text = exchanges
        .iter()
        .zip(&levels)
        .map(|(renders, level)| renders[*level].as_str())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut out = request.clone();
    out.tools = vec![];
    let mut msgs = lead;
    msgs.push(LlmMessage::user_text(format!("{}{text}", note(omitted))));
    out.messages = msgs;
    Some(out)
}

/// `fitOutput`: `prepare` sizes the output limit for a request of `budget` tokens, but `deliver` can send a
/// larger one when it cannot shrink the conversation further. Lower the limit to the room the request being sent
/// leaves in the window. The limit leaves the same margin for a low estimate that primary requests do, but a
/// summary still gets up to `SUMMARY_OUTPUT_FLOOR` of the room left without the margin. `size` is the request's
/// measured size (`(measured, estimated)`), when known; else its character estimate.
pub fn fit_output(
    mut request: LLMRequest,
    limit_output: u64,
    limit_context: u64,
    size: Option<(u64, u64)>,
) -> LLMRequest {
    let Some(current) = request.generation.as_ref().and_then(|g| g.max_tokens) else {
        return request;
    };
    let input = size.unwrap_or_else(|| (0, estimate_llm_request(&request)));
    let margin = crate::prompt::output_limit(limit_output, limit_context, Some(input), 0.0);
    let floor = SUMMARY_OUTPUT_FLOOR.min(crate::prompt::output_limit(
        limit_output,
        limit_context,
        Some((input.0 + input.1, 0)),
        0.0,
    ));
    let max_tokens = current.min(margin.max(floor) as f64);
    if max_tokens == current {
        return request;
    }
    if let Some(g) = request.generation.as_mut() {
        g.max_tokens = Some(max_tokens);
    }
    request
}

// ---------------------------------------------------------------------------------------------
// Engine integration
// ---------------------------------------------------------------------------------------------

pub(super) fn costs(model: &ResolvedModel) -> Vec<crate::usage::Cost> {
    model
        .cost()
        .iter()
        .map(|c| crate::usage::Cost {
            tier_size: c.tier.as_ref().map(|t| t.size.max(0) as u64),
            input: c.input,
            output: c.output,
            cache_read: c.cache.read,
            cache_write: c.cache.write,
        })
        .collect()
}

pub(super) fn metadata_key(model: &ResolvedModel) -> String {
    model
        .language_model
        .route
        .provider_metadata_key
        .clone()
        .unwrap_or_else(|| model.language_model.provider.clone())
}

/// `baseTranscript` system parts (no request hooks: no model-family prompt, no identity block).
pub(super) fn base_system(loaded: &Loaded, tool_names: &[&str]) -> Vec<String> {
    let base = match loaded.sel.agent.system.as_deref() {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => crate::prompt::render(crate::prompt::SYSTEM, tool_names),
    };
    [base, loaded.initial.clone()]
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect()
}

/// `estimatePrompt` for a loaded context with the given tool definitions.
pub fn estimate_prompt(loaded: &Loaded, tools: &[ToolEntry]) -> (u64, u64) {
    let names: Vec<&str> = tools.iter().map(ToolEntry::name).collect();
    let model = &loaded.resolved;
    estimate_prompt_view(&PromptView {
        messages: &loaded.messages,
        model: model.model_ref(),
        provider_metadata_key: metadata_key(model),
        input_modalities: &model.capabilities().input,
        system: base_system(loaded, &names),
        tools,
    })
}
