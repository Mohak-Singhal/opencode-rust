//! Tool calls as ACP updates (`acp/tool.ts`): kinds, titles, locations, raw input and the
//! pending/running/completed/error tool-call updates.

use oc_tools::patch::Hunk;
use serde_json::{Map, Value, json};

use super::protocol::{absolutize, s};

pub(super) fn canonical(name: &str) -> String {
    let n = name.to_lowercase();
    crate::run::canonical_tool_name(&n).to_string()
}

fn tool_kind(name: &str) -> &'static str {
    match canonical(name).as_str() {
        "shell" => "execute",
        "webfetch" => "fetch",
        "edit" | "patch" | "write" => "edit",
        "grep"
        | "glob"
        | "context"
        | "context7_resolve_library_id"
        | "context7_get_library_docs" => "search",
        "read" => "read",
        "subagent" => "think",
        _ => "other",
    }
}

/// `patchHunks(input)`: the parsed `patchText`, or nothing when it doesn't parse.
pub(super) fn patch_hunks(input: &Value) -> Vec<Hunk> {
    let Some(text) = input
        .get("patchText")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
    else {
        return vec![];
    };
    oc_tools::patch::parse(text).unwrap_or_default()
}

pub(super) fn locations(name: &str, input: &Value, cwd: &str) -> Value {
    let str_of = |k: &str| input.get(k).and_then(Value::as_str).map(String::from);
    let values: Vec<String> = match canonical(name).as_str() {
        "shell" => vec![
            str_of("workdir")
                .or_else(|| str_of("cwd"))
                .unwrap_or_else(|| cwd.to_string()),
        ],
        "read" | "edit" | "write" => str_of("path")
            .or_else(|| str_of("filePath"))
            .into_iter()
            .collect(),
        "patch" => patch_hunks(input)
            .into_iter()
            .flat_map(|h| match h {
                Hunk::Update {
                    path, move_path, ..
                } => std::iter::once(path).chain(move_path).collect::<Vec<_>>(),
                h => vec![h.path().to_string()],
            })
            .collect(),
        "external_directory" => str_of("filepath").into_iter().collect(),
        "grep"
        | "glob"
        | "context"
        | "context7_resolve_library_id"
        | "context7_get_library_docs" => str_of("path").into_iter().collect(),
        _ => vec![],
    };
    let mut seen = vec![];
    for v in values.into_iter().filter(|v| !v.is_empty()) {
        let a = absolutize(&v, cwd);
        if !seen.contains(&a) {
            seen.push(a);
        }
    }
    Value::Array(seen.into_iter().map(|p| json!({"path": p})).collect())
}

fn tool_title(name: &str, input: &Value, fallback: Option<&str>) -> String {
    if canonical(name) == "shell" {
        return input
            .get("command")
            .and_then(Value::as_str)
            .or_else(|| input.get("cmd").and_then(Value::as_str))
            .or(fallback)
            .unwrap_or(name)
            .to_string();
    }
    fallback
        .filter(|f| !f.is_empty())
        .unwrap_or(name)
        .to_string()
}

fn raw_input(name: &str, input: &Value, cwd: &str) -> Value {
    if canonical(name) != "shell"
        || input.get("cwd").is_some_and(|v| !v.is_null() && v != "")
        || input
            .get("workdir")
            .is_some_and(|v| !v.is_null() && v != "")
    {
        return input.clone();
    }
    let mut o = input.as_object().cloned().unwrap_or_default();
    o.insert("cwd".into(), json!(cwd));
    Value::Object(o)
}

pub(super) fn pending_tool_call(
    id: &str,
    name: &str,
    input: &Value,
    title: Option<&str>,
    cwd: &str,
) -> Value {
    json!({"toolCallId": id, "name": name, "title": tool_title(name, input, title), "kind": tool_kind(name), "status": "pending", "locations": locations(name, input, cwd), "rawInput": raw_input(name, input, cwd)})
}

pub(super) fn running_update(id: &str, name: &str, input: &Value, cwd: &str) -> Value {
    json!({"toolCallId": id, "status": "in_progress", "kind": tool_kind(name), "title": tool_title(name, input, None), "locations": locations(name, input, cwd), "rawInput": raw_input(name, input, cwd)})
}

fn tool_content(content: &Value) -> Vec<Value> {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^data:([^;,]+)(?:;[^,]*)*;base64,(.*)$").expect("constant regex")
    });
    content
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|p| {
            if s(p, "type") == "text" {
                return Some(json!({"type": "content", "content": {"type": "text", "text": s(p, "text")}}));
            }
            let c = RE.captures(s(p, "uri"))?;
            let mime = c.get(1)?.as_str();
            let data = c.get(2)?.as_str();
            mime.starts_with("image/").then(|| json!({"type": "content", "content": {"type": "image", "mimeType": mime, "data": data}}))
        })
        .collect()
}

pub(super) fn completed_update(
    id: &str,
    name: &str,
    input: &Value,
    content: &Value,
    metadata: Option<&Value>,
    cwd: &str,
) -> Value {
    let normalized = tool_content(content);
    let first_text = content
        .as_array()
        .and_then(|a| a.iter().find(|p| s(p, "type") == "text"))
        .map(|p| s(p, "text").to_string());
    let read = if canonical(name) == "read" {
        first_text
            .as_deref()
            .and_then(crate::run::read_display_text)
    } else {
        None
    };
    let is_image = |p: &Value| p.pointer("/content/type").and_then(Value::as_str) == Some("image");
    let images: Vec<Value> = normalized.iter().filter(|p| is_image(p)).cloned().collect();
    let mut all: Vec<Value> = match read {
        Some(r) => vec![json!({"type": "content", "content": {"type": "text", "text": r}})],
        None => normalized
            .iter()
            .filter(|p| !is_image(p))
            .cloned()
            .collect(),
    };
    all.extend(images);
    let mut raw = Map::new();
    if let Some(m) = metadata {
        raw.insert("metadata".into(), m.clone());
    }
    json!({"toolCallId": id, "status": "completed", "locations": locations(name, input, cwd), "content": all, "rawOutput": raw})
}

pub(super) fn error_update(
    id: &str,
    name: &str,
    input: &Value,
    content: &Value,
    metadata: Option<&Value>,
    error: &str,
    cwd: &str,
) -> Value {
    let mut c = tool_content(content);
    c.push(json!({"type": "content", "content": {"type": "text", "text": error}}));
    let mut raw = Map::new();
    if let Some(m) = metadata {
        raw.insert("metadata".into(), m.clone());
    }
    raw.insert("error".into(), json!(error));
    json!({"toolCallId": id, "status": "failed", "kind": tool_kind(name), "title": tool_title(name, input, None), "locations": locations(name, input, cwd), "rawInput": raw_input(name, input, cwd), "content": c, "rawOutput": raw})
}
