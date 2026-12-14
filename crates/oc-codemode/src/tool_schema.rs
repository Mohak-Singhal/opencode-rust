//! JSON Schema → TypeScript signature rendering for the model-visible tool catalog. Port of `tool-schema.ts`.

use crate::data::quote;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};
use std::collections::HashSet;

mod doc;
mod refs;
mod typescript;

use doc::jsdoc;
use refs::{definition_name, guarded};
use typescript::{Ctx, js_entries, render};

#[cfg(test)]
use refs::has_unresolved_ref;

/// How a tool's input or output is described.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ToolSchema {
    /// A render-only JSON Schema document (`$defs`/`definitions` inside it are honored).
    Json(Json),
    /// A pre-built schema document with top-level definitions, as Effect's `Schema.toJsonSchemaDocument` produces
    /// (`None` when it could not be built: renders as `unknown`). `empty_document` is the document used for the
    /// empty-input check of an input schema.
    Document {
        document: Option<(Json, Map<String, Json>)>,
        empty_document: Option<Json>,
    },
}

impl ToolSchema {
    pub fn json(schema: Json) -> ToolSchema {
        ToolSchema::Json(schema)
    }
}

pub fn is_identifier_segment(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '$' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

fn render_literal(value: &Json) -> String {
    crate::data::stringify(value, "")
}

fn render_key(name: &str) -> String {
    if is_identifier_segment(name) {
        name.to_string()
    } else {
        quote(name)
    }
}

static EMPTY: std::sync::LazyLock<Map<String, Json>> = std::sync::LazyLock::new(Map::new);

fn obj(schema: &Json) -> &Map<String, Json> {
    match schema {
        Json::Object(m) => m,
        _ => &EMPTY,
    }
}

fn field<'a>(schema: &'a Map<String, Json>, key: &str) -> Option<&'a Json> {
    schema.get(key)
}

fn is_truthy(v: Option<&Json>) -> bool {
    match v {
        None | Some(Json::Null) => false,
        Some(Json::Bool(b)) => *b,
        Some(Json::Number(n)) => n.as_f64().map(|f| f != 0.0 && !f.is_nan()).unwrap_or(false),
        Some(Json::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

fn type_str(schema: &Map<String, Json>) -> Option<&str> {
    schema.get("type").and_then(|t| t.as_str())
}

// Effect encodes an unchecked `number` as `number | "Infinity" | "-Infinity" | "NaN"`.
fn effect_number_sentinel(schema: &Map<String, Json>) -> bool {
    type_str(schema) == Some("string")
        && matches!(schema.get("enum"), Some(Json::Array(values)) if !values.is_empty()
            && values.iter().all(|v| matches!(v.as_str(), Some("NaN" | "Infinity" | "-Infinity"))))
}

const ANNOTATIONS: [&str; 6] = [
    "title",
    "description",
    "default",
    "examples",
    "readOnly",
    "writeOnly",
];

/// Effect's `{ not: { type: "null" } }` marker for a struct with no properties: TypeScript's `{}`.
pub fn is_effect_empty_struct(schema: &Json) -> bool {
    let schema = obj(schema);
    let Some(not) = schema.get("not") else {
        return false;
    };
    let not = obj(not);
    not.get("type").and_then(|t| t.as_str()) == Some("null")
        && not.len() == 1
        && schema
            .keys()
            .all(|k| k == "not" || ANNOTATIONS.contains(&k.as_str()))
}

/// `jsonSchemaToTypeScript`
pub fn json_schema_to_typescript(schema: &Json, pretty: bool) -> String {
    guarded(|| {
        render(
            schema,
            &Ctx {
                definitions: Map::new(),
                pretty,
            },
            0,
            &HashSet::new(),
        )
    })
}

/// Renders a schema record.
pub fn schema_to_typescript(schema: &ToolSchema, pretty: bool) -> String {
    match schema {
        ToolSchema::Json(s) => json_schema_to_typescript(s, pretty),
        ToolSchema::Document {
            document: Some((s, defs)),
            ..
        } => guarded(|| {
            render(
                s,
                &Ctx {
                    definitions: defs.clone(),
                    pretty,
                },
                0,
                &HashSet::new(),
            )
        }),
        ToolSchema::Document { document: None, .. } => "unknown".into(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputProperty {
    pub name: String,
    pub description: Option<String>,
    pub required: bool,
}

/// `inputDocument`: the input schema with its definitions, a top-level `$ref` resolved.
fn input_document(input: &ToolSchema) -> Option<(Json, Map<String, Json>)> {
    let (schema, definitions) = match input {
        ToolSchema::Json(s) => {
            let mut defs = Map::new();
            for key in ["definitions", "$defs"] {
                if let Some(Json::Object(d)) = obj(s).get(key) {
                    for (k, v) in d {
                        defs.insert(k.clone(), v.clone());
                    }
                }
            }
            (s.clone(), defs)
        }
        ToolSchema::Document {
            document: Some((s, d)),
            ..
        } => (s.clone(), d.clone()),
        ToolSchema::Document { document: None, .. } => return None,
    };
    match obj(&schema).get("$ref") {
        None => Some((schema, definitions)),
        Some(r) => {
            let resolved = r
                .as_str()
                .and_then(definition_name)
                .and_then(|n| definitions.get(&n).cloned())?;
            Some((resolved, definitions))
        }
    }
}

pub fn input_properties(input: &ToolSchema) -> Vec<InputProperty> {
    let Some((schema, _)) = input_document(input) else {
        return Vec::new();
    };
    let s = obj(&schema);
    let required: HashSet<String> = match s.get("required") {
        Some(Json::Array(r)) => r
            .iter()
            .filter_map(|x| x.as_str().map(String::from))
            .collect(),
        _ => HashSet::new(),
    };
    match field(s, "properties") {
        Some(Json::Object(props)) => js_entries(props)
            .into_iter()
            .map(|(name, value)| InputProperty {
                name: name.clone(),
                description: obj(value)
                    .get("description")
                    .and_then(|d| d.as_str())
                    .map(String::from),
                required: required.contains(name),
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// A freeform tool's one required string field, which programs pass directly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StringParameter {
    /// The field the string fills.
    pub name: String,
    /// The call's parameter list: `(/** desc */ name: string)`.
    pub signature: String,
}

/// `stringParameter`: a freeform tool whose input is one required string field takes that string directly:
/// `tools.patch(patchText: string)`.
pub fn string_parameter(input: &ToolSchema) -> Option<StringParameter> {
    let (schema, definitions) = input_document(input)?;
    let s = obj(&schema);
    let Some(Json::Object(props)) = field(s, "properties") else {
        return None;
    };
    let fields = js_entries(props);
    let [(name, field_schema)] = fields.as_slice() else {
        return None;
    };
    if obj(field_schema).get("type").and_then(Json::as_str) != Some("string") {
        return None;
    }
    let required = matches!(s.get("required"), Some(Json::Array(r)) if r.iter().any(|x| x.as_str() == Some(name.as_str())));
    if !required {
        return None;
    }
    let label = if is_identifier_segment(name) {
        name.as_str()
    } else {
        "input"
    };
    let rendered = guarded(|| {
        render(
            field_schema,
            &Ctx {
                definitions,
                pretty: false,
            },
            0,
            &HashSet::new(),
        )
    });
    let doc = jsdoc(field_schema, "");
    let doc = doc
        .strip_suffix('\n')
        .map(|d| format!("{d} "))
        .unwrap_or(doc);
    Some(StringParameter {
        name: (*name).clone(),
        signature: format!("({doc}{label}: {rendered})"),
    })
}

pub fn is_empty_input(input: &ToolSchema) -> bool {
    match input {
        ToolSchema::Json(_) => schema_to_typescript(input, false) == "{}",
        ToolSchema::Document { empty_document, .. } => empty_document
            .as_ref()
            .map(is_effect_empty_struct)
            .unwrap_or(false),
    }
}

pub fn output_typescript(output: Option<&ToolSchema>, pretty: bool) -> String {
    match output {
        None => "void".into(),
        Some(s) => schema_to_typescript(s, pretty),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// `stringParameter` (codemode 2.3.0): one required string field, its JSDoc kept on one line, a label for
    /// names that are not identifiers, and `$ref` inputs resolved.
    #[test]
    fn string_parameter_signatures() {
        let sig = |schema: Json| {
            string_parameter(&ToolSchema::Json(schema)).map(|p| (p.name, p.signature))
        };
        assert_eq!(
            sig(
                json!({"type": "object", "properties": {"url": {"type": "string", "description": "Page URL"}}, "required": ["url"]})
            ),
            Some(("url".into(), "(/** Page URL */ url: string)".into()))
        );
        assert_eq!(
            sig(
                json!({"type": "object", "properties": {"patch-text": {"type": "string", "enum": ["a", "b"]}}, "required": ["patch-text"]})
            ),
            Some(("patch-text".into(), "(input: \"a\" | \"b\")".into()))
        );
        let long = "x".repeat(130);
        assert_eq!(
            sig(json!({"type": "object", "properties": {"code": {"type": "string", "description": long}}, "required": ["code"]})).unwrap().1,
            format!("(/**\n * {long}\n */ code: string)")
        );
        assert_eq!(
            sig(
                json!({"$ref": "#/$defs/In", "$defs": {"In": {"type": "object", "properties": {"q": {"type": "string"}}, "required": ["q"]}}})
            ),
            Some(("q".into(), "(q: string)".into()))
        );
        assert_eq!(
            sig(json!({"type": "object", "properties": {"q": {"type": "string"}}})),
            None
        );
        assert_eq!(
            sig(
                json!({"type": "object", "properties": {"q": {"type": "number"}}, "required": ["q"]})
            ),
            None
        );
        assert_eq!(
            sig(
                json!({"type": "object", "properties": {"q": {"type": "string"}, "r": {"type": "string"}}, "required": ["q", "r"]})
            ),
            None
        );
    }

    #[test]
    fn renders_objects_and_docs() {
        let schema = json!({
            "type": "object",
            "properties": {
                "server": { "type": "string", "description": "MCP server name as configured. Omit to list every server." },
                "limit": { "type": "integer", "minimum": 1 },
                "tags": { "type": "array", "items": { "type": "string" } },
                "kind": { "enum": ["a", "b"] }
            },
            "required": ["limit"]
        });
        assert_eq!(
            json_schema_to_typescript(&schema, false),
            "{ server?: string; limit: number; tags?: Array<string>; kind?: \"a\" | \"b\" }"
        );
        assert_eq!(
            json_schema_to_typescript(&schema, true),
            "{\n  /** MCP server name as configured. Omit to list every server. */\n  server?: string,\n  /** @integer @minimum 1 */\n  limit: number,\n  tags?: Array<string>,\n  kind?: \"a\" | \"b\",\n}"
        );
    }

    #[test]
    fn refs_and_unions() {
        let schema = json!({
            "$defs": { "Item": { "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"] } },
            "anyOf": [{ "$ref": "#/$defs/Item" }, { "type": "null" }]
        });
        assert_eq!(
            json_schema_to_typescript(&schema, false),
            "{ id: string } | null"
        );
        assert_eq!(
            json_schema_to_typescript(&json!({"$ref": "#/$defs/Missing"}), false),
            "unknown"
        );
        assert_eq!(
            json_schema_to_typescript(&json!({"type": ["string", "null"]}), false),
            "string | null"
        );
    }

    #[test]
    fn memoized_reference_scan_keeps_shared_schemas_and_cycles_correct() {
        let shared = json!({
            "allOf": [{ "$ref": "#/$defs/Shared" }, { "properties": { "again": { "$ref": "#/$defs/Shared" } } }],
            "$defs": { "Shared": { "type": "object", "properties": { "count": { "type": "number" } } } }
        });
        let shared_defs = shared["$defs"].as_object().unwrap().clone();
        assert!(!has_unresolved_ref(&shared, &shared_defs));

        let cyclic = json!({
            "allOf": [{ "$ref": "#/$defs/A" }, { "$ref": "#/$defs/B" }],
            "$defs": {
                "A": { "properties": { "shared": { "$ref": "#/$defs/Shared" } } },
                "B": { "properties": { "shared": { "$ref": "#/$defs/Shared" } } },
                "Shared": { "properties": { "a": { "$ref": "#/$defs/A" } } }
            }
        });
        let cyclic_defs = cyclic["$defs"].as_object().unwrap().clone();
        assert!(has_unresolved_ref(&cyclic, &cyclic_defs));
    }
}
