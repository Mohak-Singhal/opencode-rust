//! The worker wire format: decoding results, encoding extensions, and writing JSON lines.

use std::io::Write;
use std::sync::Arc;

use serde::Serialize;
use serde_json::Value as Json;

use super::ExtensionDefinition;
use crate::codemode::{ExecResult, ToolCall};
use crate::host::Extension;
use crate::interp::errors::{Diagnostic, DiagnosticKind};

pub(super) fn decode_result(value: Json) -> ExecResult {
    let logs = value.get("logs").and_then(Json::as_array).map(|items| {
        items
            .iter()
            .filter_map(Json::as_str)
            .map(str::to_owned)
            .collect()
    });
    let truncated = value
        .get("truncated")
        .and_then(Json::as_bool)
        .unwrap_or(false);
    let tool_calls: Vec<ToolCall> = value
        .get("toolCalls")
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default();
    if value.get("ok") == Some(&Json::Bool(true)) {
        // Session-op payloads (leaf-1.2.3) carry bindings/snapshot at top level:
        // preserve the whole object as the value so handles can read them.
        let session_payload = value.get("bindings").is_some()
            || value.get("snapshot").is_some()
            || value.get("unloaded").is_some()
            || value.get("runs").is_some();
        ExecResult::Success {
            value: if session_payload {
                value.clone()
            } else {
                value.get("value").cloned().unwrap_or(Json::Null)
            },
            warnings: value
                .get("warnings")
                .cloned()
                .and_then(|value| serde_json::from_value(value).ok()),
            logs,
            truncated,
            tool_calls,
        }
    } else {
        let error = value
            .get("error")
            .cloned()
            .and_then(|value| serde_json::from_value(value).ok())
            .unwrap_or_else(|| {
                Diagnostic::new(
                    DiagnosticKind::ExecutionFailure,
                    "Bun Code Mode returned an invalid failure.",
                )
            });
        ExecResult::Failure {
            error,
            logs,
            truncated,
            tool_calls,
        }
    }
}

pub(super) fn encode_extensions(
    extensions: &[Arc<dyn Extension>],
    functions: &Arc<std::sync::Mutex<crate::bun_host_values::FunctionRegistry>>,
) -> Result<Vec<ExtensionDefinition>, String> {
    let mut definitions = Vec::with_capacity(extensions.len());
    for extension in extensions {
        let mut registry = functions
            .lock()
            .map_err(|_| "Bun Code Mode extension registry was poisoned.".to_string())?;
        let globals = extension
            .values()
            .into_iter()
            .map(|(name, value)| {
                let crate::bun_host_values::FunctionRegistry {
                    functions: registered,
                    getters,
                    next_id,
                } = &mut *registry;
                let value = crate::bun_host_values::encode(&value, registered, getters, next_id);
                (name, value)
            })
            .collect();
        definitions.push(ExtensionDefinition {
            name: extension.name().to_string(),
            globals,
            modules: extension.modules(),
        });
    }
    Ok(definitions)
}

pub(super) fn b64_encode(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

pub(super) fn write_json_line(
    writer: &mut impl Write,
    value: &impl Serialize,
) -> std::io::Result<()> {
    let encoded = serde_json::to_string(value).map_err(std::io::Error::other)?;
    let encoded = encoded
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    writer.write_all(encoded.as_bytes())?;
    writer.write_all(b"\n")
}

pub(super) fn failure(message: &str) -> ExecResult {
    ExecResult::Failure {
        error: Diagnostic::new(DiagnosticKind::ExecutionFailure, message),
        logs: None,
        truncated: false,
        tool_calls: Vec::new(),
    }
}
