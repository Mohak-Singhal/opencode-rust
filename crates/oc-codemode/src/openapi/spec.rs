//! Spec analysis: references, directional (`readOnly`/`writeOnly`) projection, schema normalization, parameters,
//! bodies, responses, operation paths, servers, and security. Port of `openapi/spec.ts`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use serde_json::{Map, Value as Json, json};

use super::json_schema::{from_schema_open_api_3_0, from_schema_open_api_3_1};
use super::types::{
    ApiKeyLocation, Body, BodyMode, InputField, InputLocation, OpenApiError, ParameterStyle,
    Parsed, SecurityRequirement, SecurityScheme,
};
use crate::data::js_ordered;

mod directional;
mod operations;
mod paths;
mod security;

pub(crate) use directional::Direction;
use directional::{DirectionCache, contains_directional};
pub(crate) use paths::{input_schema, operation_path, with_definitions};
pub(crate) use security::{
    operation_security_requirements, security_requirements, security_schemes, spec_server_url,
    validate_base_url,
};

pub(crate) const METHODS: [&str; 8] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];
const IGNORED_HEADER_PARAMETERS: [&str; 3] = ["accept", "content-type", "authorization"];

pub(crate) fn is_record(value: Option<&Json>) -> Option<&Map<String, Json>> {
    match value {
        Some(Json::Object(map)) => Some(map),
        _ => None,
    }
}

fn as_array(value: Option<&Json>) -> &[Json] {
    match value {
        Some(Json::Array(items)) => items,
        _ => &[],
    }
}

pub(crate) fn non_empty_string(value: Option<&Json>) -> Option<&str> {
    match value {
        Some(Json::String(s)) if !s.is_empty() => Some(s),
        _ => None,
    }
}

/// JS `String.prototype.trim`.
pub(crate) fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| (c as u32) <= 0xFFFF && crate::number::is_js_whitespace(c as u16))
}

/// `mediaType.split(";")[0].trim().toLowerCase()`.
pub(crate) fn normalize_media_type(media_type: &str) -> String {
    js_trim(media_type.split(';').next().unwrap_or("")).to_lowercase()
}

pub(crate) fn is_json_media_type(media_type: &str) -> bool {
    let normalized = normalize_media_type(media_type);
    normalized == "application/json" || normalized.ends_with("+json")
}

fn resolve_pointer<'a>(root: &'a Json, reference: &str) -> Option<&'a Json> {
    let mut item = Some(root);
    for segment in reference.get(2..).unwrap_or("").split('/') {
        let segment = segment.replace("~1", "/").replace("~0", "~");
        item = is_record(item).and_then(|map| map.get(&segment));
    }
    item
}

/// Follows local `#/` references (cycle-safe) to the referenced value.
pub(crate) fn resolve<'a>(document: &'a Json, value: Option<&'a Json>) -> Option<&'a Json> {
    let mut current = value;
    let mut seen: HashSet<&str> = HashSet::new();
    loop {
        let Some(map) = is_record(current) else {
            return current;
        };
        let Some(reference) = non_empty_string(map.get("$ref")) else {
            return current;
        };
        if !reference.starts_with("#/") || seen.contains(reference) {
            return current;
        }
        match resolve_pointer(document, reference) {
            None => return current,
            Some(target) => {
                seen.insert(reference);
                current = Some(target);
            }
        }
    }
}

/// One document being converted, with its projection caches.
pub(crate) struct Spec<'a> {
    pub document: &'a Json,
    open_api_3_0: bool,
    directional: bool,
    request: DirectionCache,
    response: DirectionCache,
}

/// Parameter, body, and resulting input fields before input names are assigned.
struct PlannedField {
    name: String,
    location: InputLocation,
    required: bool,
    schema: Json,
    style: Option<ParameterStyle>,
    explode: Option<bool>,
}

type PlannedBody = (Vec<PlannedField>, Option<Body>);

pub(crate) struct OperationInput {
    pub fields: Vec<InputField>,
    pub body: Option<Body>,
}

impl<'a> Spec<'a> {
    pub fn new(document: &'a Json) -> Spec<'a> {
        let open_api_3_0 =
            non_empty_string(is_record(Some(document)).and_then(|d| d.get("openapi")))
                .is_some_and(|v| v.starts_with("3.0"));
        Spec {
            document,
            open_api_3_0,
            directional: contains_directional(document),
            request: DirectionCache::default(),
            response: DirectionCache::default(),
        }
    }

    pub fn has_directional_schemas(&self) -> bool {
        self.directional
    }

    fn field(&self, key: &str) -> Option<&'a Json> {
        is_record(Some(self.document)).and_then(|d| d.get(key))
    }
}

#[cfg(test)]
mod tests {
    use super::paths::{fallback_operation_id, sanitize_operation_segment};
    use super::security::has_template;

    #[test]
    fn operation_ids() {
        assert_eq!(
            fallback_operation_id("get", "/organizations/{organizationId}/users/{id}"),
            "getOrganizationsByOrganizationidUsersById"
        );
        assert_eq!(sanitize_operation_segment("--9lives!!x--"), "_9lives_x");
        assert_eq!(sanitize_operation_segment("..."), "operation");
    }

    #[test]
    fn templates() {
        assert!(has_template("https://{host}/x"));
        assert!(!has_template("https://h/{}"));
        assert!(has_template("https://h/{{a}}"));
    }
}
