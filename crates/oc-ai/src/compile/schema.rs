//! Tool schema projection (`tool-schema.ts`, `gemini-json-schema.ts`): Moonshot and Gemini sanitizers and tool dedupe.

use crate::json::Object;
use crate::types::{LLMRequest, ToolEntry};
use indexmap::IndexMap;
use serde_json::Value;

pub(super) fn object_root(schema: &Object) -> Object {
    let type_ = schema.get("type");
    let not_null = schema
        .get("not")
        .and_then(Value::as_object)
        .map(|n| n.len() == 1 && n.get("type").and_then(Value::as_str) == Some("null"))
        .unwrap_or(false);
    let is_object_or_undefined = type_.is_none() || type_.and_then(Value::as_str) == Some("object");
    let with_type_first = |skip: &str| {
        let mut out = Object::new();
        out.insert("type".into(), Value::String("object".into()));
        for (k, v) in schema {
            if k == skip {
                continue;
            }
            if k == "type" {
                // spread later overwrites the first `type` key in place (same position)
                out.insert(k.clone(), v.clone());
                continue;
            }
            out.insert(k.clone(), v.clone());
        }
        out
    };
    if is_object_or_undefined && not_null {
        return with_type_first("not");
    }
    if type_.is_some() {
        return schema.clone();
    }
    let any_of_object = schema
        .get("anyOf")
        .and_then(Value::as_array)
        .map(|branches| {
            branches.iter().any(|b| {
                b.as_object()
                    .map(|o| {
                        o.len() == 1 && o.get("type").and_then(Value::as_str) == Some("object")
                    })
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false);
    if any_of_object {
        return with_type_first("anyOf");
    }
    with_type_first("")
}

fn enum_type(values: &[Value]) -> Option<Value> {
    let mut types: Vec<&str> = vec![];
    for v in values {
        let t = match v {
            Value::Null => "null",
            Value::Array(_) => "array",
            Value::String(_) => "string",
            Value::Number(_) => "number",
            Value::Bool(_) => "boolean",
            Value::Object(_) => "object",
        };
        if !types.contains(&t) {
            types.push(t);
        }
    }
    if types.len() == 1 {
        return Some(Value::String(types[0].into()));
    }
    if types.len() == 2 && types.contains(&"null") {
        let non_null = types
            .iter()
            .find(|t| **t != "null")
            .expect("types has exactly one non-null entry");
        return Some(Value::Array(vec![
            Value::String((*non_null).into()),
            Value::String("null".into()),
        ]));
    }
    None
}

fn tuple_items_schema(items: &[Value]) -> Value {
    let projected: Vec<Value> = items.iter().map(moonshot_node).collect();
    match projected.len() {
        0 => Value::Object(Object::new()),
        1 => projected
            .into_iter()
            .next()
            .expect("projected has exactly one element"),
        _ => {
            let mut o = Object::new();
            o.insert("anyOf".into(), Value::Array(projected));
            Value::Object(o)
        }
    }
}

fn moonshot_node(schema: &Value) -> Value {
    match schema {
        Value::Array(items) => Value::Array(items.iter().map(moonshot_node).collect()),
        Value::Object(obj) => {
            if let Some(Value::String(r)) = obj.get("$ref") {
                let mut o = Object::new();
                o.insert("$ref".into(), Value::String(r.clone()));
                return Value::Object(o);
            }
            let inferred = if obj.get("type").is_none() {
                obj.get("enum")
                    .and_then(Value::as_array)
                    .and_then(|e| enum_type(e))
            } else {
                None
            };
            let mut out = Object::new();
            if let Some(t) = inferred {
                out.insert("type".into(), t);
            }
            for (key, value) in obj {
                // Literal values are copied, and schema maps are mapped entry by entry so property names
                // such as `type` or `items` are never read as keywords.
                if VALUES.contains(&key.as_str()) {
                    out.insert(key.clone(), value.clone());
                    continue;
                }
                if SCHEMA_MAPS.contains(&key.as_str())
                    && let Value::Object(map) = value
                {
                    out.insert(
                        key.clone(),
                        Value::Object(
                            map.iter()
                                .map(|(k, v)| (k.clone(), moonshot_node(v)))
                                .collect(),
                        ),
                    );
                    continue;
                }
                if key == "items" {
                    if obj.get("prefixItems").is_some_and(Value::is_array) {
                        continue;
                    }
                    if let Value::Array(items) = value {
                        out.insert(key.clone(), tuple_items_schema(items));
                        continue;
                    }
                }
                if key == "prefixItems" {
                    let Value::Array(prefix) = value else {
                        if !obj.contains_key("items") {
                            out.insert("items".into(), Value::Object(Object::new()));
                        }
                        continue;
                    };
                    let mut all = prefix.clone();
                    match obj.get("items") {
                        Some(rest @ Value::Object(_)) => all.push(rest.clone()),
                        Some(Value::Array(rest)) => all.extend(rest.iter().cloned()),
                        _ => {}
                    }
                    out.insert("items".into(), tuple_items_schema(&all));
                    continue;
                }
                if key == "unevaluatedItems" {
                    continue;
                }
                out.insert(key.clone(), moonshot_node(value));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Moonshot/Kimi schema sanitizer.
pub fn moonshot_schema(schema: &Object) -> Object {
    match moonshot_node(&Value::Object(schema.clone())) {
        Value::Object(o) => o,
        _ => Object::new(),
    }
}

const SCHEMA_MAPS: &[&str] = &[
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
    "dependencies",
];
const VALUES: &[&str] = &["const", "default", "enum", "examples", "dependentRequired"];

fn gemini_normalize_node(schema: &Value) -> Value {
    match schema {
        Value::Array(items) => Value::Array(items.iter().map(gemini_normalize_node).collect()),
        Value::Object(obj) => {
            let properties = obj.get("properties").and_then(Value::as_object);
            let mut out = Object::new();
            for (key, value) in obj {
                let k = key.as_str();
                if VALUES.contains(&k) {
                    out.insert(key.clone(), value.clone());
                    continue;
                }
                if SCHEMA_MAPS.contains(&k)
                    && let Value::Object(map) = value
                {
                    out.insert(
                        key.clone(),
                        Value::Object(
                            map.iter()
                                .map(|(n, v)| (n.clone(), gemini_normalize_node(v)))
                                .collect(),
                        ),
                    );
                    continue;
                }
                if k == "required"
                    && let (Some(props), Value::Array(names)) = (properties, value)
                {
                    out.insert(
                        key.clone(),
                        Value::Array(
                            names
                                .iter()
                                .filter(|n| {
                                    n.as_str().map(|s| props.contains_key(s)).unwrap_or(false)
                                })
                                .cloned()
                                .collect(),
                        ),
                    );
                    continue;
                }
                if k == "exclusiveMinimum"
                    && let Value::Bool(b) = value
                {
                    if *b && let Some(min) = obj.get("minimum").filter(|m| m.is_number()) {
                        out.insert(key.clone(), min.clone());
                    }
                    continue;
                }
                if k == "exclusiveMaximum"
                    && let Value::Bool(b) = value
                {
                    if *b && let Some(max) = obj.get("maximum").filter(|m| m.is_number()) {
                        out.insert(key.clone(), max.clone());
                    }
                    continue;
                }
                if k == "minimum" && obj.get("exclusiveMinimum") == Some(&Value::Bool(true)) {
                    continue;
                }
                if k == "maximum" && obj.get("exclusiveMaximum") == Some(&Value::Bool(true)) {
                    continue;
                }
                if k == "items"
                    && let Value::Array(items) = value
                {
                    out.insert(
                        "prefixItems".into(),
                        Value::Array(items.iter().map(gemini_normalize_node).collect()),
                    );
                    continue;
                }
                if k == "additionalItems" && obj.get("items").map(Value::is_array).unwrap_or(false)
                {
                    out.insert("items".into(), gemini_normalize_node(value));
                    continue;
                }
                out.insert(key.clone(), gemini_normalize_node(value));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn cut_loops(schema: &Value, target: &str, safe: bool) -> Value {
    match schema {
        Value::Array(items) => {
            Value::Array(items.iter().map(|i| cut_loops(i, target, safe)).collect())
        }
        Value::Object(obj) => {
            if obj.get("$ref").and_then(Value::as_str) == Some(target) && !safe {
                return Value::Object(Object::new());
            }
            let required: Vec<&str> = obj
                .get("required")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let min_items_positive = obj
                .get("minItems")
                .map(|v| match v {
                    Value::Number(n) => n.as_f64().map(|f| f > 0.0).unwrap_or(false),
                    Value::String(s) => s.trim().parse::<f64>().map(|f| f > 0.0).unwrap_or(false),
                    Value::Bool(b) => *b,
                    _ => false,
                })
                .unwrap_or(false);
            let mut out = Object::new();
            for (key, value) in obj {
                let k = key.as_str();
                let mapped = if VALUES.contains(&k) {
                    value.clone()
                } else if k == "items" {
                    cut_loops(value, target, safe || !min_items_positive)
                } else if k == "properties" && value.is_object() {
                    Value::Object(
                        value
                            .as_object()
                            .expect("is_object was checked in the branch condition")
                            .iter()
                            .map(|(name, child)| {
                                (
                                    name.clone(),
                                    cut_loops(
                                        child,
                                        target,
                                        safe || !required.contains(&name.as_str()),
                                    ),
                                )
                            })
                            .collect(),
                    )
                } else if SCHEMA_MAPS.contains(&k) && value.is_object() {
                    Value::Object(
                        value
                            .as_object()
                            .expect("is_object was checked in the branch condition")
                            .iter()
                            .map(|(n, c)| (n.clone(), cut_loops(c, target, safe)))
                            .collect(),
                    )
                } else {
                    cut_loops(value, target, safe)
                };
                out.insert(key.clone(), mapped);
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// `GeminiJsonSchema.normalize`.
pub fn gemini_schema(schema: &Object) -> Object {
    let normalized = gemini_normalize_node(&Value::Object(schema.clone()));
    let Value::Object(normalized) = normalized else {
        return Object::new();
    };
    let mut mapped = Object::new();
    for (key, value) in &normalized {
        if (key == "$defs" || key == "definitions") && value.is_object() {
            mapped.insert(
                key.clone(),
                Value::Object(
                    value
                        .as_object()
                        .expect("is_object was checked before this branch")
                        .iter()
                        .map(|(name, def)| {
                            (
                                name.clone(),
                                cut_loops(def, &format!("#/{key}/{name}"), false),
                            )
                        })
                        .collect(),
                ),
            );
        } else {
            mapped.insert(key.clone(), value.clone());
        }
    }
    match cut_loops(&Value::Object(mapped), "#", false) {
        Value::Object(o) => o,
        _ => Object::new(),
    }
}

pub(super) fn sanitizer_for(request: &LLMRequest) -> Option<String> {
    if let Some(s) = request
        .model
        .compatibility
        .as_ref()
        .and_then(|c| c.sanitizer.clone())
    {
        return Some(s);
    }
    if let Some(s) = request.model.route.protocol.sanitizer() {
        return Some(s.into());
    }
    let lower = request.model.id.to_lowercase();
    if lower.contains("gemini") {
        Some("gemini".into())
    } else if lower.contains("kimi") {
        Some("moonshot".into())
    } else {
        None
    }
}

fn project_schema(schema: &Object, sanitizer: Option<&str>) -> Object {
    let root = object_root(schema);
    match sanitizer {
        Some("gemini") => gemini_schema(&root),
        Some("moonshot") => moonshot_schema(&root),
        _ => root,
    }
}

pub(super) fn project_tools(tools: &[ToolEntry], sanitizer: Option<&str>) -> Vec<ToolEntry> {
    tools
        .iter()
        .map(|t| match t {
            ToolEntry::Tool(def) => {
                let mut def = def.clone();
                def.input_schema = project_schema(&def.input_schema, sanitizer);
                ToolEntry::Tool(def)
            }
            ToolEntry::Namespace(ns) => {
                let mut ns = ns.clone();
                ns.tools = project_tools(&ns.tools, sanitizer);
                ToolEntry::Namespace(ns)
            }
        })
        .collect()
}

/// Dedupe per sibling level by `"<type>:<name>"` (last definition wins, first position).
pub(super) fn dedupe_tools(tools: &[ToolEntry]) -> Vec<ToolEntry> {
    let mut map: IndexMap<String, ToolEntry> = IndexMap::new();
    for tool in tools {
        map.insert(
            format!("{}:{}", tool.type_name(), tool.name()),
            tool.clone(),
        );
    }
    map.into_values()
        .map(|t| match t {
            ToolEntry::Namespace(mut ns) => {
                ns.tools = dedupe_tools(&ns.tools);
                ToolEntry::Namespace(ns)
            }
            other => other,
        })
        .collect()
}
