//! Input schemas with definitions, and tool paths derived from `operationId`s or method and path.

use std::collections::HashSet;

use serde_json::{Map, Value as Json};

use super::non_empty_string;
use crate::data::js_ordered;
use crate::openapi::types::InputField;

pub(crate) fn with_definitions(schema: Json, definitions: &Map<String, Json>) -> Json {
    if definitions.is_empty() {
        return schema;
    }
    let Json::Object(mut schema) = schema else {
        return schema;
    };
    let mut entries: Vec<(String, Json)> = definitions
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if let Some(Json::Object(local)) = schema.get("$defs") {
        entries.extend(local.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    schema.insert("$defs".into(), Json::Object(js_ordered(entries)));
    Json::Object(schema)
}

pub(crate) fn input_schema(fields: &[InputField], definitions: &Map<String, Json>) -> Json {
    let required: Vec<Json> = fields
        .iter()
        .filter(|f| f.required)
        .map(|f| Json::String(f.input_name.clone()))
        .collect();
    let mut schema = Map::new();
    schema.insert("type".into(), Json::String("object".into()));
    schema.insert(
        "properties".into(),
        Json::Object(js_ordered(
            fields
                .iter()
                .map(|f| (f.input_name.clone(), f.schema.clone()))
                .collect(),
        )),
    );
    if !required.is_empty() {
        schema.insert("required".into(), Json::Array(required));
    }
    with_definitions(Json::Object(schema), definitions)
}

pub(super) fn sanitize_operation_segment(raw: &str) -> String {
    let mut replaced = String::new();
    let mut in_run = false;
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '$' {
            replaced.push(c);
            in_run = false;
        } else if !in_run {
            replaced.push('_');
            in_run = true;
        }
    }
    let trimmed = replaced.trim_matches('_');
    let out = if trimmed.starts_with(|c: char| c.is_ascii_digit()) {
        format!("_{trimmed}")
    } else {
        trimmed.to_string()
    };
    if out.is_empty() {
        "operation".into()
    } else {
        out
    }
}

pub(super) fn fallback_operation_id(method: &str, path: &str) -> String {
    let mut words: Vec<String> = vec![method.to_string()];
    for part in path.split('/').filter(|p| !p.is_empty()) {
        let parts: Vec<&str> = if part.starts_with('{') && part.ends_with('}') && part.len() >= 2 {
            vec!["by", &part[1..part.len() - 1]]
        } else {
            vec![part]
        };
        for piece in parts {
            words.extend(
                piece
                    .split(|c: char| !c.is_ascii_alphanumeric())
                    .filter(|w| !w.is_empty())
                    .map(String::from),
            );
        }
    }
    words
        .iter()
        .enumerate()
        .map(|(index, word)| {
            let lower = word.to_lowercase();
            if index == 0 {
                lower
            } else {
                let mut chars = lower.chars();
                match chars.next() {
                    Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                    None => String::new(),
                }
            }
        })
        .collect()
}

fn capitalize(segment: &str) -> String {
    let mut chars = segment.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn is_operation_path_available(
    segments: &[String],
    used: &HashSet<String>,
    namespaces: &HashSet<String>,
) -> bool {
    let key = segments.join(".");
    if used.contains(&key) || namespaces.contains(&key) {
        return false;
    }
    (0..segments.len().saturating_sub(1)).all(|index| !used.contains(&segments[..=index].join(".")))
}

pub(crate) fn operation_path(
    method: &str,
    path: &str,
    operation: &Map<String, Json>,
    used: &HashSet<String>,
    namespaces: &HashSet<String>,
) -> Vec<String> {
    let raw: Vec<String> = match non_empty_string(operation.get("operationId")) {
        None => vec![fallback_operation_id(method, path)],
        Some(id) => id.split('.').map(String::from).collect(),
    };
    let segments: Vec<String> = raw.iter().map(|s| sanitize_operation_segment(s)).collect();
    if is_operation_path_available(&segments, used, namespaces) {
        return segments;
    }
    let conflict = (0..segments.len().saturating_sub(1))
        .find(|index| used.contains(&segments[..=*index].join(".")));
    if let Some(conflict) = conflict
        && conflict + 1 < segments.len()
    {
        let mut collapsed = Vec::new();
        for (index, segment) in segments.iter().enumerate() {
            if index == conflict {
                collapsed.push(format!("{segment}{}", capitalize(&segments[index + 1])));
            } else if index != conflict + 1 {
                collapsed.push(segment.clone());
            }
        }
        if is_operation_path_available(&collapsed, used, namespaces) {
            return collapsed;
        }
    }
    let fallback = segments.join("_");
    let mut index = 2;
    loop {
        let candidate = vec![format!("{fallback}_{index}")];
        if is_operation_path_available(&candidate, used, namespaces) {
            return candidate;
        }
        index += 1;
    }
}
