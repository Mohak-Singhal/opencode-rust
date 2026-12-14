//! Token estimates for parts, messages, tools, and requests, and the compaction ceiling.

use oc_ai::LLMRequest;
use oc_ai::types::{
    ContentPart, Message as LlmMessage, Role, SystemPart, ToolContent as LlmToolContent, ToolEntry,
    ToolResultValue,
};
use oc_config::schema::CompactionBuffer;
use oc_schema::Message;
use oc_schema::message::CompactionStatus;
use oc_schema::types::ModelRef;
use serde_json::Value;

use super::{IMAGE_TOKEN_ESTIMATE, PDF_TOKEN_ESTIMATE, RESERVE_MIN, RESERVE_SHARE};

// ---------------------------------------------------------------------------------------------
// Token estimates (`util/token.ts` + compaction.ts:925-963)
// ---------------------------------------------------------------------------------------------

pub(super) fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// `Token.estimate`: `max(0, round(length / 4))` with the UTF-16 length (JS `Math.round`: halves round up).
pub fn token_estimate(s: &str) -> u64 {
    ((js_len(s) + 2) / 4) as u64
}

pub(super) fn json_encode(v: &Value) -> String {
    oc_ai::json::encode(v)
}

/// Gemini spends about 300 tokens a second on video and 32 on audio, so each token is about 500 or 650 base64
/// characters (v2.4.6 compaction.ts, #68645).
const VIDEO_BASE64_PER_TOKEN: u64 = 500;
const AUDIO_BASE64_PER_TOKEN: u64 = 650;

/// `estimateMedia(mime, base64Length)`: audio and video are counted by their size; a video costs at least what one
/// frame, an image, does.
pub(crate) fn estimate_media(mime: &str, base64_len: usize) -> u64 {
    let t = mime.to_lowercase();
    let len = base64_len as u64;
    if t.starts_with("image/") {
        IMAGE_TOKEN_ESTIMATE
    } else if t == "application/pdf" {
        PDF_TOKEN_ESTIMATE
    } else if t.starts_with("video/") {
        IMAGE_TOKEN_ESTIMATE.max(len.div_ceil(VIDEO_BASE64_PER_TOKEN))
    } else if t.starts_with("audio/") {
        len.div_ceil(AUDIO_BASE64_PER_TOKEN)
    } else {
        0
    }
}

pub fn estimate_part(part: &ContentPart) -> u64 {
    match part {
        // An encrypted native compaction has no locally measurable size.
        ContentPart::Compaction(c) => {
            token_estimate(c.text.clone().flatten().as_deref().unwrap_or(""))
        }
        ContentPart::Effort(_) => 0,
        ContentPart::Text(t) => token_estimate(&t.text),
        ContentPart::Reasoning(r) => token_estimate(&r.text),
        ContentPart::Media(m) => {
            estimate_media(&m.media.media_type(), crate::prompt::encoded_len(&m.media))
        }
        ContentPart::ToolCall(c) => token_estimate(&format!("{}{}", c.name, json_encode(&c.input))),
        ContentPart::ToolResult(r) => match &r.result {
            ToolResultValue::Content(items) => items
                .iter()
                .map(|c| match c {
                    LlmToolContent::Text { text } => token_estimate(text),
                    LlmToolContent::File { mime, uri, .. } => estimate_media(mime, uri.len()),
                })
                .sum(),
            ToolResultValue::Json(v) | ToolResultValue::Text(v) | ToolResultValue::Error(v) => {
                match v {
                    Value::String(s) => token_estimate(s),
                    other => token_estimate(&json_encode(other)),
                }
            }
        },
    }
}

pub fn estimate_message(message: &LlmMessage) -> u64 {
    message.content.iter().map(estimate_part).sum()
}

/// Only what providers receive; `metadata` and `native` stay local.
pub fn estimate_tool(tool: &ToolEntry) -> u64 {
    match tool {
        ToolEntry::Tool(t) => token_estimate(&format!(
            "{}{}{}",
            t.name,
            t.description,
            json_encode(&Value::Object(t.input_schema.clone()))
        )),
        ToolEntry::Namespace(n) => {
            token_estimate(&format!(
                "{}{}",
                n.name,
                n.description.as_deref().unwrap_or("")
            )) + n.tools.iter().map(estimate_tool).sum::<u64>()
        }
    }
}

/// `estimateRequest({system, tools, messages})`
pub fn estimate_request(
    system: &[SystemPart],
    tools: &[ToolEntry],
    messages: &[LlmMessage],
) -> u64 {
    system.iter().map(|p| token_estimate(&p.text)).sum::<u64>()
        + tools.iter().map(estimate_tool).sum::<u64>()
        + messages.iter().map(estimate_message).sum::<u64>()
}

pub(super) fn estimate_llm_request(r: &LLMRequest) -> u64 {
    estimate_request(&r.system, &r.tools, &r.messages)
}

/// `inputWindow`: the largest prompt the model takes, or 0 when unknown. Unknown limits are reported as 0, and an
/// unknown input limit falls back to the context window. The context window also holds the reply, so an input limit
/// above it, as some catalogs and config overrides report, cannot be used in full.
pub(super) fn window(context: i64, input: Option<i64>) -> i64 {
    match input {
        Some(i) if i != 0 && context != 0 => i.min(context),
        Some(i) if i != 0 => i,
        _ => context,
    }
}

/// `calculateCeiling(limit, buffer)`: the largest request the model takes while leaving room for its reply:
/// `RESERVE_SHARE` of the window, or `RESERVE_MIN` when that is more. A window too small to give up
/// `RESERVE_MIN` keeps `RESERVE_SHARE`. `None` is +∞ (unknown window: auto compaction never triggers).
pub fn calculate_ceiling(
    context: i64,
    input: Option<i64>,
    buffer: Option<&CompactionBuffer>,
) -> Option<i64> {
    let window = window(context, input);
    if window <= 0 {
        return None;
    }
    // A buffer that leaves no room, such as one set for a larger model, is ignored.
    if let Some(tokens) = buffer.map(|b| b.tokens(window))
        && tokens < window
    {
        return Some(window - tokens);
    }
    let share = (window as f64 * RESERVE_SHARE).floor() as i64;
    Some(
        window
            - share.max(if window >= 2 * RESERVE_MIN {
                RESERVE_MIN
            } else {
                0
            }),
    )
}

/// `summaryRoom`: the largest summary request that leaves `RESERVE_MIN` of the window for the summary, or less when
/// the request cannot generate that much (`output`, its output limit). Zero for an unknown window.
pub fn summary_room(context: i64, input: Option<i64>, output: Option<f64>) -> i64 {
    let output = output.unwrap_or(RESERVE_MIN as f64);
    (window(context, input) - (RESERVE_MIN as f64).min(output) as i64).max(0)
}

/// Another provider's count may describe a native window this model cannot replay, so only the current
/// provider's counts are trusted.
pub fn has_measured_prompt(message: &Message, model: &ModelRef) -> bool {
    let Message::Assistant(a) = message else {
        return false;
    };
    a.model.provider_id == model.provider_id
        && a.error.is_none()
        && a.tokens
            .as_ref()
            .is_some_and(|t| t.input + t.cache.read + t.cache.write > 0)
}

pub(super) fn is_completed_compaction(message: &Message) -> bool {
    matches!(message, Message::Compaction(c) if matches!(c.status, CompactionStatus::Completed { .. }))
}

/// History loads from the latest completed compaction, so a previous one is always the first message.
pub fn previous_compaction(messages: &[Message]) -> Option<&Message> {
    messages.first().filter(|m| is_completed_compaction(m))
}

pub(super) fn previous_summary(m: &Message) -> Option<&str> {
    match m {
        Message::Compaction(c) => match &c.status {
            CompactionStatus::Completed { summary, .. } => Some(summary.as_str()),
            _ => None,
        },
        _ => None,
    }
}

/// What `estimatePrompt` needs from a loaded context: history, the model, the base transcript system parts
/// (`agent.system || system.txt`, then the instruction baseline) and the tool definitions.
pub struct PromptView<'a> {
    pub messages: &'a [Message],
    pub model: ModelRef,
    pub provider_metadata_key: String,
    pub input_modalities: &'a [String],
    pub system: Vec<String>,
    pub tools: &'a [ToolEntry],
}

/// `estimatePrompt`: `measured` is what the provider reported at the latest response, `estimated` is the text since.
pub fn estimate_prompt_view(view: &PromptView) -> (u64, u64) {
    let anchor_index = view
        .messages
        .iter()
        .rposition(|m| has_measured_prompt(m, &view.model));
    let anchor = anchor_index.map(|i| &view.messages[i]);
    let slice = &view.messages[anchor_index.unwrap_or(0)..];
    let mut sent =
        crate::lower::to_llm_messages(slice, &view.model, Some(&view.provider_metadata_key));
    crate::prompt::unsupported_parts(&mut sent, view.input_modalities, "");
    crate::prompt::bound_images(&mut sent);
    // The anchor's usage covers its own output, but not its local tool results, which the provider never saw.
    let anchor_id = anchor.map(|a| a.id().to_string());
    let unmeasured: Vec<LlmMessage> = sent
        .into_iter()
        .filter(|m| m.role != Role::Assistant || m.id.as_deref() != anchor_id.as_deref())
        .collect();
    let tokens = match anchor {
        Some(Message::Assistant(a)) => a.tokens,
        _ => None,
    };
    let Some(t) = tokens else {
        let system: Vec<SystemPart> = view.system.iter().map(SystemPart::text).collect();
        return (0, estimate_request(&system, view.tools, &unmeasured));
    };
    (
        t.input + t.cache.read + t.cache.write + t.output + t.reasoning,
        unmeasured.iter().map(estimate_message).sum(),
    )
}

// ---------------------------------------------------------------------------------------------
// Split + text rendering
// ---------------------------------------------------------------------------------------------

/// `oldestToDrop`: walk from the newest item accumulating sizes while `total + size <= budget`; returns the
/// index of the first kept item.
pub fn oldest_to_drop<T>(items: &[T], size: impl Fn(&T) -> u64, budget: i64) -> usize {
    let mut total: i64 = 0;
    let mut start = items.len();
    while start > 0 {
        let next = total.saturating_add(size(&items[start - 1]) as i64);
        if next > budget {
            break;
        }
        total = next;
        start -= 1;
    }
    start
}
