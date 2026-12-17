//! Payload validation with Effect Schema's error messages.
//!
//! Upstream decodes request bodies with Effect Schema (`effect@4` `SchemaParser`, errors `"first"`) and
//! formats the issue with `SchemaIssue.makeFormatterDefault` (`"<message>\n  at [\"key\"][0]"`). Serde
//! errors look nothing like that, and serde accepts strings that upstream rejects through brand checks
//! (`Session.ID` must start with `"ses"`). So every JSON body is first checked against the operation's
//! request schema in the embedded `openapi.json` (the encoded side of the Effect schema), reproducing:
//!
//! * `Missing key` for absent required properties, properties checked in declaration order;
//! * `Expected <expected>` for type mismatches, where `<expected>` is the schema identifier (the
//!   component name) or the structural description (`string`, `number`, `object`, `"a" | "b"`,
//!   `string | null`; `SchemaAST.getExpected`);
//! * union candidate selection by runtime type, literal value and discriminator sentinels
//!   (`SchemaAST.getCandidateIndex`): no candidate reports the whole union, one candidate reports that
//!   member's issue, several failing candidates report every member issue (one per line);
//! * check messages (`a string starting with "ses"`, `an integer`, `a value greater than 0`, ...).
//!
//! `{"not": {}}` is `Schema.Never` (an `optionalKey(Never)` property that must be absent): any value fails
//! with `Expected never`. Constructs the document does not express precisely (`allOf`, other `not`s,
//! untyped schemas) are accepted, so the checker never rejects a body upstream would accept.

use std::collections::HashMap;
use std::sync::LazyLock;

use serde_json::Value;

mod container;
mod describe;
mod scalar;
mod union;

use self::container::{check_array, check_object};
use self::describe::{
    deref, is_empty_object, js, literal, literals, mismatch, runtime_type, same_literal, type_of,
};
#[cfg(test)]
use self::scalar::starts_with_prefix;
use self::scalar::{check_number, check_string};
use self::union::check_union;

struct Doc {
    components: serde_json::Map<String, Value>,
    bodies: HashMap<String, Value>,
}

static DOC: LazyLock<Doc> = LazyLock::new(|| {
    let doc: Value =
        serde_json::from_str(crate::OPENAPI_JSON).expect("embedded openapi.json parses");
    let components = doc
        .pointer("/components/schemas")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut bodies = HashMap::new();
    if let Some(paths) = doc.get("paths").and_then(Value::as_object) {
        for item in paths.values() {
            for op in item.as_object().into_iter().flat_map(|o| o.values()) {
                let (Some(id), Some(schema)) = (
                    op.get("operationId").and_then(Value::as_str),
                    op.pointer("/requestBody/content/application~1json/schema"),
                ) else {
                    continue;
                };
                bodies.insert(id.to_string(), schema.clone());
            }
        }
    }
    Doc { components, bodies }
});

/// One formatted issue line group (`message` + optional path).
type Issue = Vec<String>;

#[derive(Clone)]
enum Seg {
    Key(String),
    Index(usize),
}

fn render(path: &[Seg]) -> String {
    path.iter()
        .map(|s| match s {
            Seg::Key(k) => format!("[{}]", serde_json::to_string(k).unwrap_or_default()),
            Seg::Index(i) => format!("[{i}]"),
        })
        .collect()
}

fn issue(path: &[Seg], message: String) -> Issue {
    if path.is_empty() {
        vec![message]
    } else {
        vec![format!("{message}\n  at {}", render(path))]
    }
}

/// Validate `body` against the request schema of `operation`; `Some(message)` describes the first issue.
pub fn payload_issue(operation: &str, body: &Value) -> Option<String> {
    let schema = DOC.bodies.get(operation)?;
    let mut path = Vec::new();
    check(schema, None, body, &mut path)
        .err()
        .map(|lines| lines.join("\n"))
}

/// Validate each of `items` against the component schema `component`, reporting paths as `[key][index]…`.
/// For bodies whose document schema leaves the items untyped because the server upgrades them before
/// decoding (`experimental.session.import` `messages`).
pub fn items_issue(component: &str, key: &str, items: &[Value]) -> Option<String> {
    let schema = serde_json::json!({ "$ref": format!("#/components/schemas/{component}") });
    let mut path = vec![Seg::Key(key.into())];
    for (index, item) in items.iter().enumerate() {
        path.push(Seg::Index(index));
        if let Err(lines) = check(&schema, None, item, &mut path) {
            return Some(lines.join("\n"));
        }
        path.pop();
    }
    None
}

/// Definitions of schemas validated with [`schema_issue`] (`$defs`), by name, kept for the process.
static DEFINITIONS: LazyLock<parking_lot::RwLock<HashMap<String, &'static Value>>> =
    LazyLock::new(Default::default);

/// Validate `value` against a JSON Schema document of an Effect schema (`Schema.toJsonSchemaDocument`, its
/// definitions under `$defs`); `Some(message)` describes the first issue like Effect's `SchemaError`. Used for
/// the inputs of plugin RPC methods, which are not part of the OpenAPI document.
pub fn schema_issue(schema: &Value, value: &Value) -> Option<String> {
    if let Some(defs) = schema.get("$defs").and_then(Value::as_object) {
        let missing: Vec<(&String, &Value)> = {
            let known = DEFINITIONS.read();
            defs.iter()
                .filter(|(name, _)| !known.contains_key(*name))
                .collect()
        };
        if !missing.is_empty() {
            let mut known = DEFINITIONS.write();
            for (name, def) in missing {
                known
                    .entry(name.clone())
                    .or_insert_with(|| Box::leak(Box::new(def.clone())));
            }
        }
    }
    let mut path = Vec::new();
    BETWEEN.set(true);
    let issue = check(schema, None, value, &mut path)
        .err()
        .map(|lines| lines.join("\n"));
    BETWEEN.set(false);
    issue
}

thread_local! {
    /// Set while [`schema_issue`] checks: `minimum` with `maximum` is Effect's `isBetween`.
    static BETWEEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn check(schema: &Value, name: Option<&str>, v: &Value, path: &mut Vec<Seg>) -> Result<(), Issue> {
    let (schema, inner) = deref(schema);
    let name = name.or(inner);
    if schema
        .get("not")
        .and_then(Value::as_object)
        .is_some_and(|n| n.is_empty())
    {
        return Err(issue(path, "Expected never".into()));
    }
    if let Some(members) = schema.get("allOf").and_then(Value::as_array) {
        for member in members {
            check(member, name, v, path)?;
        }
        return Ok(());
    }
    if let Some(members) = schema.get("anyOf").and_then(Value::as_array) {
        return check_union(schema, name, members, v, path);
    }
    if let Some(l) = literal(schema) {
        return if same_literal(l, v) {
            Ok(())
        } else {
            Err(mismatch(path, schema, name))
        };
    }
    if let Some(ls) = literals(schema) {
        return if ls.iter().any(|l| same_literal(l, v)) {
            Ok(())
        } else {
            Err(mismatch(path, schema, name))
        };
    }
    match type_of(schema) {
        Some("string") => check_string(schema, name, v, path),

        Some(t @ ("number" | "integer")) => check_number(t, schema, name, v, path),

        Some("boolean") => {
            if v.is_boolean() {
                Ok(())
            } else {
                Err(mismatch(path, schema, name))
            }
        }
        Some("null") => {
            if v.is_null() {
                Ok(())
            } else {
                Err(mismatch(path, schema, name))
            }
        }
        Some("array") => check_array(schema, name, v, path),

        Some("object") => check_object(schema, name, v, path),

        // Untyped / allOf / other `not`s: accept.
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests;
