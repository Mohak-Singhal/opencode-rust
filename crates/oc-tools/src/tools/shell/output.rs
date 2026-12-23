//! The structured result a shell call or job reports and its rendering as a tool result.

use super::BACKGROUND_INSTRUCTION;
use crate::shell::result as shell_result;
use crate::shell::result::Output;
use crate::tool::{ToolResult, meta};
use oc_schema::ToolContent;
use serde_json::{Value, json};

/// A finished command's result as its call or job reports it (`Output`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ShellOutput {
    pub base: Output,
    /// Expanded result returned to a Code Mode script; `base` stays at the model-facing cap.
    pub(super) structured_base: Option<Output>,
    pub(super) shell_id: Option<String>,
    pub(super) running: bool,
    /// Seconds from the command's start to its end (or to now, for a command still running).
    pub(super) wall_time_seconds: f64,
    /// The output file, when the output was cut or the command runs on in the background.
    pub(super) output_path: Option<String>,
    pub(super) pid: Option<u32>,
}

pub(super) fn result_messages(output: &ShellOutput, timeout: Option<u64>) -> Vec<String> {
    let notice = if output.running {
        Some(BACKGROUND_INSTRUCTION.to_string())
    } else {
        shell_result::notice(&output.base, timeout)
    };
    let mut out = Vec::new();
    if output.base.output.is_empty() {
        out.push(shell_result::no_output(output.base.exit));
    } else {
        out.push(output.base.output.clone());
    }
    if let Some(n) = notice {
        out.push(n);
    }
    out
}

/// `wallTimeSeconds`: elapsed seconds, never negative.
pub(super) fn wall_time_seconds(started: u64, end: u64) -> f64 {
    end.saturating_sub(started) as f64 / 1_000.0
}

/// The structured output (`StructuredOutput`), in its schema's key order: small fields before the large output
/// (2.4.1).
pub(super) fn structured(output: &ShellOutput) -> Value {
    let base = output.structured_base.as_ref().unwrap_or(&output.base);
    let mut value = serde_json::Map::new();
    if let Some(id) = &output.shell_id {
        value.insert("shellID".into(), json!(id));
    }
    value.insert(
        "exitCode".into(),
        base.exit.map_or(Value::Null, |exit| json!(exit)),
    );
    if let Some(signal) = &base.signal {
        value.insert("signal".into(), json!(signal));
    }
    // Why the command ended without an exit code, when that is known (2.4.1).
    if let Some(killed) = &base.killed {
        value.insert("killed".into(), json!(killed));
    }
    value.insert("truncated".into(), json!(base.truncated));
    if (output.running || base.truncated)
        && let Some(path) = &output.output_path
    {
        value.insert("fullOutputPath".into(), json!(path));
    }
    if let Some(pid) = output.pid {
        value.insert("pid".into(), json!(pid));
    }
    // A JS number: whole seconds have no fraction.
    let seconds = output.wall_time_seconds;
    value.insert(
        "wallTimeSeconds".into(),
        if seconds.fract() == 0.0 {
            json!(seconds as i64)
        } else {
            json!(seconds)
        },
    );
    value.insert("output".into(), json!(base.output));
    Value::Object(value)
}

pub(super) fn tool_result(output: ShellOutput, timeout: Option<u64>) -> ToolResult {
    let mut metadata = meta(vec![(
        "status",
        json!(if output.running {
            "running"
        } else {
            "completed"
        }),
    )]);
    for (k, v) in shell_result::metadata(&output.base) {
        metadata.insert(k, v);
    }
    if let Some(id) = &output.shell_id {
        metadata.insert("shellID".into(), json!(id));
    }
    if let Some(pid) = output.pid {
        metadata.insert("pid".into(), json!(pid));
    }
    ToolResult {
        content: result_messages(&output, timeout)
            .into_iter()
            .map(|text| ToolContent::Text { text })
            .collect(),
        output: Some(structured(&output)),
        metadata: Some(metadata),
    }
}

/// `backgroundText`: what a call whose command moved to the background returns; `timeout` (ms) when its foreground
/// timeout moved it there.
pub(super) fn background_text(
    info: &oc_schema::message::ShellInfo,
    timeout: Option<u64>,
) -> String {
    let mut lines = vec![format!(
        "Command moved to the background (shell ID: {}).",
        info.id
    )];
    if let Some(pid) = info.pid {
        lines.push(format!("PID: {pid}"));
    }
    lines.push(format!("Output is streaming to: {}", info.file));
    if let Some(timeout) = timeout {
        lines.push(String::new());
        lines.push(format!(
            "The command did not finish within its timeout of {} seconds and was moved to the background. Do not start another copy while it is running.",
            crate::util::js::number(timeout as f64 / 1_000.0)
        ));
    }
    lines.join("\n")
}

pub(super) fn background_result(
    info: &oc_schema::message::ShellInfo,
    now: u64,
    timeout: Option<u64>,
) -> ShellOutput {
    ShellOutput {
        base: Output {
            output: background_text(info, timeout),
            truncated: false,
            ..Default::default()
        },
        structured_base: None,
        shell_id: Some(info.id.clone()),
        running: true,
        wall_time_seconds: wall_time_seconds(info.time.started, now),
        output_path: Some(info.file.clone()),
        pid: info.pid,
    }
}
