//! Shaping results: JSON number normalization and bounding the result and logs to the output budget.

use serde_json::Value as Json;

use super::ExecResult;
use crate::data::json_number;
use crate::interp::errors::{Diagnostic, DiagnosticKind};

pub(super) fn normalize_numbers(value: Json) -> Json {
    match value {
        Json::Number(n) => json_number(n.as_f64().unwrap_or(0.0)),
        Json::Array(a) => Json::Array(a.into_iter().map(normalize_numbers).collect()),
        Json::Object(m) => Json::Object(
            m.into_iter()
                .map(|(k, v)| (k, normalize_numbers(v)))
                .collect(),
        ),
        other => other,
    }
}

fn utf8_truncate(value: &str, max_bytes: usize) -> &str {
    if value.len() <= max_bytes {
        return value;
    }
    let mut end = max_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

// Warnings have a separate budget so result data cannot starve diagnostics.
pub(crate) fn bound_output(result: ExecResult, max: usize) -> ExecResult {
    let mut truncated = false;
    let mut value = Json::Null;
    let mut value_bytes = 0;
    let (warnings, logs) = match &result {
        ExecResult::Success {
            value: v,
            warnings,
            logs,
            ..
        } => {
            let serialized = crate::data::stringify(v, "");
            let bytes = serialized.len();
            if bytes > max {
                truncated = true;
                value = Json::String(format!(
                    "{} [result truncated: {bytes} bytes exceeds the {max}-byte output limit; return a smaller value]",
                    utf8_truncate(&serialized, max)
                ));
                value_bytes = max;
            } else {
                value = v.clone();
                value_bytes = bytes;
            }
            (
                warnings.clone().unwrap_or_default(),
                logs.clone().unwrap_or_default(),
            )
        }
        ExecResult::Failure { logs, .. } => (Vec::new(), logs.clone().unwrap_or_default()),
    };
    let mut kept_warnings = Vec::new();
    let mut warning_bytes = 0;
    for w in &warnings {
        let bytes = serde_json::to_string(w)
            .expect("plain data types serialize to JSON")
            .len()
            + 1;
        if warning_bytes + bytes > max {
            break;
        }
        warning_bytes += bytes;
        kept_warnings.push(w.clone());
    }
    if kept_warnings.len() < warnings.len() {
        truncated = true;
        kept_warnings.push(Diagnostic::new(
            DiagnosticKind::Truncated,
            format!(
                "{} additional warnings omitted by the output limit.",
                warnings.len() - kept_warnings.len()
            ),
        ));
    }
    let mut kept = Vec::new();
    let budget = max.saturating_sub(value_bytes);
    let mut log_bytes = 0;
    for line in &logs {
        let bytes = line.len() + 1;
        if log_bytes + bytes > budget {
            break;
        }
        log_bytes += bytes;
        kept.push(line.clone());
    }
    if kept.len() < logs.len() {
        truncated = true;
        kept.push(format!(
            "[logs truncated: showing {} of {} lines]",
            kept.len(),
            logs.len()
        ));
    }
    if !truncated {
        return result;
    }
    let logs_part = if kept.is_empty() { None } else { Some(kept) };
    match result {
        ExecResult::Success { tool_calls, .. } => ExecResult::Success {
            value,
            warnings: if kept_warnings.is_empty() {
                None
            } else {
                Some(kept_warnings)
            },
            logs: logs_part,
            truncated: true,
            tool_calls,
        },
        ExecResult::Failure {
            error, tool_calls, ..
        } => ExecResult::Failure {
            error,
            logs: logs_part,
            truncated: true,
            tool_calls,
        },
    }
}
