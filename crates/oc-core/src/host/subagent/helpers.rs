//! Free helpers for subagent/LLM Code Mode calls (split from `subagent` for size).

use serde_json::Value;

pub(super) fn structured_prompt(prompt: &str, schema: Option<&Value>) -> String {
    if schema.is_some() {
        format!(
            "{prompt}\n\nWhen you are done, call `{}` exactly once with your final result. Do not answer in prose.",
            crate::codemode::agents::OUTPUT_TOOL
        )
    } else {
        prompt.to_string()
    }
}

pub(super) fn worker_frame(prompt: &str, structured: bool) -> String {
    format!(
        "You are a subagent started by a Code Mode script. The script reads your response as data as soon as you stop; no person reads it.\n- Do the task below, and only that task.\n- If a background script or shell command is running and your answer depends on it, wait for it before finishing instead of ending your turn early. Anything still running when the worker closes is stopped.\n{}\n\nTask:\n{}",
        if structured {
            format!(
                "- When done, call `{}` once with your result. Do not put the result in a text reply.",
                crate::codemode::agents::OUTPUT_TOOL
            )
        } else {
            "- End with the result itself as your final message: no greetings, confirmations or summary. If asked for JSON, reply with only the JSON, without a code fence.".into()
        },
        prompt,
    )
}

pub(super) fn apply_effort_variant(
    variants: &[oc_ai::catalog::types::Variant],
    selected: Option<&str>,
    effort: Option<&str>,
    default_low: bool,
) -> Option<String> {
    if effort.is_none() && !default_low {
        return selected.map(str::to_string);
    }
    if variants.is_empty() {
        return selected.map(str::to_string);
    }
    const EFFORTS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];
    let index = effort.and_then(|e| EFFORTS.iter().position(|item| *item == e));
    let preferred: Vec<&str> = if let Some(index) = index {
        EFFORTS[..=index]
            .iter()
            .rev()
            .copied()
            .chain(EFFORTS[index + 1..].iter().copied())
            .collect()
    } else {
        vec!["low", "minimal", "none"]
    };
    preferred
        .into_iter()
        .find(|candidate| variants.iter().any(|variant| variant.id == *candidate))
        .map(str::to_string)
        .or_else(|| selected.map(str::to_string))
}

/// The text of the last completed assistant message, or its error.
pub(super) fn last_answer(messages: Vec<(i64, oc_schema::Message)>) -> Result<String, String> {
    messages
        .into_iter()
        .rev()
        .find_map(|(_, message)| match message {
            oc_schema::Message::Assistant(assistant) if assistant.time.completed.is_some() => {
                if let Some(error) = assistant.error {
                    Some(Err(format!("{}: {}", error.kind, error.message)))
                } else {
                    let text = assistant
                        .content
                        .iter()
                        .filter_map(|part| match part {
                            oc_schema::message::AssistantContent::Text { text, .. } => {
                                Some(text.as_str())
                            }
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n\n");
                    Some(Ok(text))
                }
            }
            _ => None,
        })
        .ok_or_else(|| "The agent finished without a text response.".to_string())?
}
