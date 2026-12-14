//! Encoding browser commands and decoding results, control features and input schema checks.

use super::failure::BrowserResult;
use super::{MAX_FILE_BYTES, files, tools};
use base64::Engine;
use oc_schema::types::Effect;
use serde_json::{Map, Value, json};

/// The `Browser.Command` the desktop retrieves: the action (`type` first, like its schema), the tab's
/// generation and the upload bytes. Uploads carry the files' names instead of server paths.
pub(super) fn encode_command(
    action: &Value,
    tab: Option<&Value>,
    uploads: &[files::File],
) -> Value {
    let kind = action["type"].as_str().unwrap_or_default();
    let mut encoded = Map::new();
    encoded.insert("type".into(), json!(kind));
    let properties = tools::operation(kind)
        .and_then(|op| op.input_schema["properties"].as_object().cloned())
        .unwrap_or_default();
    for key in properties.keys() {
        if let Some(value) = action.get(key) {
            encoded.insert(key.clone(), value.clone());
        }
    }
    if matches!(kind, "files.upload" | "files.drop") {
        encoded.insert(
            "paths".into(),
            json!(uploads.iter().map(|f| f.name.clone()).collect::<Vec<_>>()),
        );
    }
    let mut command = Map::new();
    command.insert("action".into(), Value::Object(encoded));
    if let Some(generation) = tab.and_then(|t| t.get("generation")) {
        command.insert("generation".into(), generation.clone());
    }
    let engine = base64::engine::general_purpose::STANDARD;
    let files: Vec<Value> =
        uploads.iter().map(|f| json!({ "id": f.id, "name": f.name, "mime": f.mime, "data": engine.encode(&f.data) })).collect();
    command.insert("files".into(), Value::Array(files));
    Value::Object(command)
}

/// Decodes a successful outcome's `Browser.Result` (file bytes from base64).
pub(super) fn decode_result(result: &Value) -> Result<BrowserResult, String> {
    let engine = base64::engine::general_purpose::STANDARD;
    let mut files = Vec::new();
    for (index, file) in result["files"].as_array().into_iter().flatten().enumerate() {
        let data = engine
            .decode(file["data"].as_str().unwrap_or_default())
            .map_err(|_| format!("Invalid base64 string\n  at [\"outcome\"][\"result\"][\"files\"][{index}][\"data\"]"))?;
        if data.len() > MAX_FILE_BYTES {
            return Err(format!(
                "Expected a value with a length of at most {MAX_FILE_BYTES}\n  at [\"outcome\"][\"result\"][\"files\"][{index}][\"data\"]"
            ));
        }
        files.push(files::File {
            id: file["id"].as_str().unwrap_or_default().into(),
            name: file["name"].as_str().unwrap_or_default().into(),
            mime: file["mime"].as_str().unwrap_or_default().into(),
            data,
        });
    }
    Ok(BrowserResult {
        value: result["value"].clone(),
        files,
    })
}

/// The first issue of decoding `input` against an RPC input schema (or an operation's output schema), as
/// Effect's `SchemaError` message reads (`SchemaIssue.makeFormatterDefault`).
pub(super) fn control_for_features(mut control: Value, tunnel_enabled: bool) -> Value {
    if tunnel_enabled && control.get("type").and_then(Value::as_str) == Some("attached") {
        control["capabilities"] = json!(["tunnel.ws.v1"]);
    }
    control
}

pub(crate) fn input_issue(schema: &Value, input: &Value) -> Option<String> {
    let issues = oc_tools::validate::validate(schema, input, oc_tools::validate::Flavor::Effect);
    let issue = issues.first()?;
    let path: String = issue
        .path
        .iter()
        .map(|segment| match segment {
            oc_tools::validate::PathSegment::Key(key) => {
                format!("[{}]", serde_json::to_string(key).unwrap_or_default())
            }
            oc_tools::validate::PathSegment::Index(index) => format!("[{index}]"),
        })
        .collect();
    Some(if path.is_empty() {
        issue.message.clone()
    } else {
        format!("{}\n  at {path}", issue.message)
    })
}
