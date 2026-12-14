//! Operations: component definitions, parameters, request bodies, and successful responses as tool input and output.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value as Json, json};

use super::directional::Direction;
use super::paths::with_definitions;
use super::{
    IGNORED_HEADER_PARAMETERS, OperationInput, PlannedBody, PlannedField, Spec, as_array,
    is_json_media_type, is_record, non_empty_string, normalize_media_type, resolve,
};
use crate::data::js_ordered;
use crate::openapi::types::{
    Body, BodyMode, InputField, InputLocation, OpenApiError, ParameterStyle, Parsed,
};

impl<'a> Spec<'a> {
    pub fn component_definitions(
        &self,
        direction: Direction,
    ) -> Result<Map<String, Json>, OpenApiError> {
        let components = is_record(self.field("components"));
        let schemas = components.and_then(|c| is_record(c.get("schemas")));
        let mut out = Vec::new();
        if let Some(schemas) = schemas {
            for (name, value) in schemas {
                out.push((name.clone(), self.project_schema(Some(value), direction)?));
            }
        }
        Ok(js_ordered(out))
    }

    fn is_binary_media_type(&self, media_type: &str, value: &'a Json) -> bool {
        let normalized = normalize_media_type(media_type);
        if !is_json_media_type(&normalized) && !normalized.starts_with("text/") {
            return true;
        }
        let Some(map) = is_record(Some(value)) else {
            return false;
        };
        let schema = resolve(self.document, map.get("schema"));
        is_record(schema).is_some_and(|s| s.get("format") == Some(&Json::String("binary".into())))
    }

    fn operation_parameters(
        &self,
        path_item: &'a Map<String, Json>,
        operation: &'a Map<String, Json>,
    ) -> Result<Parsed<Vec<PlannedField>>, OpenApiError> {
        // Operation parameters override path parameters with the same location and name (keeping the position).
        let mut declared: Vec<(String, String, String, &'a Map<String, Json>)> = Vec::new();
        for raw in as_array(path_item.get("parameters"))
            .iter()
            .chain(as_array(operation.get("parameters")))
        {
            let Some(resolved) = is_record(resolve(self.document, Some(raw))) else {
                return Ok(Err("parameter declaration is invalid or unresolved".into()));
            };
            let (Some(name), Some(location)) = (
                non_empty_string(resolved.get("name")),
                non_empty_string(resolved.get("in")),
            ) else {
                return Ok(Err(
                    "parameter declaration is missing name or location".into()
                ));
            };
            let key = format!("{location}:{name}");
            let entry = (
                key.clone(),
                name.to_string(),
                location.to_string(),
                resolved,
            );
            match declared.iter().position(|(k, ..)| *k == key) {
                Some(i) => declared[i] = entry,
                None => declared.push(entry),
            }
        }
        let mut unordered: Vec<PlannedField> = Vec::new();
        for (_, name, location, resolved) in declared {
            if location == "cookie" {
                return Ok(Err(format!("cookie parameter '{name}' is not supported")));
            }
            let location = match location.as_str() {
                "path" => InputLocation::Path,
                "query" => InputLocation::Query,
                "header" => InputLocation::Header,
                other => {
                    return Ok(Err(format!(
                        "parameter '{name}' uses unsupported location '{other}'"
                    )));
                }
            };
            if location == InputLocation::Header
                && IGNORED_HEADER_PARAMETERS.contains(&name.to_lowercase().as_str())
            {
                continue;
            }
            if resolved.get("schema").is_none() && resolved.get("content").is_none() {
                return Ok(Err(format!(
                    "parameter '{name}' declares neither schema nor content"
                )));
            }
            if resolved.get("content").is_some() {
                return Ok(Err(format!(
                    "parameter '{name}' uses unsupported content encoding"
                )));
            }
            let style_value = resolved.get("style");
            if style_value.is_some() && non_empty_string(style_value).is_none() {
                return Ok(Err(format!("parameter '{name}' has an invalid style")));
            }
            let explode_value = resolved.get("explode");
            if explode_value.is_some() && !matches!(explode_value, Some(Json::Bool(_))) {
                return Ok(Err(format!(
                    "parameter '{name}' has an invalid explode value"
                )));
            }
            let reserved = resolved.get("allowReserved");
            if reserved.is_some() && !matches!(reserved, Some(Json::Bool(_))) {
                return Ok(Err(format!(
                    "parameter '{name}' has an invalid allowReserved value"
                )));
            }
            if reserved == Some(&Json::Bool(true)) {
                return Ok(Err(format!(
                    "parameter '{name}' uses unsupported allowReserved encoding"
                )));
            }
            let declared_style = non_empty_string(style_value)
                .unwrap_or(if location == InputLocation::Query {
                    "form"
                } else {
                    "simple"
                })
                .to_string();
            if location == InputLocation::Query
                && declared_style != "form"
                && declared_style != "deepObject"
            {
                return Ok(Err(format!(
                    "query parameter '{name}' uses unsupported style '{declared_style}'"
                )));
            }
            if location != InputLocation::Query && declared_style != "simple" {
                return Ok(Err(format!(
                    "{} parameter '{name}' uses unsupported style '{declared_style}'",
                    location.as_str()
                )));
            }
            let style = match declared_style.as_str() {
                "deepObject" => ParameterStyle::DeepObject,
                "form" => ParameterStyle::Form,
                _ => ParameterStyle::Simple,
            };
            let explode = match explode_value {
                Some(Json::Bool(b)) => *b,
                _ => style == ParameterStyle::Form,
            };
            if style == ParameterStyle::DeepObject && !explode {
                return Ok(Err(format!(
                    "query parameter '{name}' uses deepObject with explode=false"
                )));
            }
            let mut schema = self.project_schema(resolved.get("schema"), Direction::Request)?;
            if let (Json::Object(base), Some(description)) =
                (&mut schema, non_empty_string(resolved.get("description")))
                && !base.contains_key("description")
            {
                base.insert("description".into(), Json::String(description.into()));
            }
            unordered.push(PlannedField {
                name,
                location,
                required: resolved.get("required") == Some(&Json::Bool(true))
                    || location == InputLocation::Path,
                schema,
                style: Some(style),
                explode: Some(explode),
            });
        }
        let mut ordered = Vec::with_capacity(unordered.len());
        for location in [
            InputLocation::Path,
            InputLocation::Query,
            InputLocation::Header,
        ] {
            let (matching, rest): (Vec<_>, Vec<_>) =
                unordered.into_iter().partition(|f| f.location == location);
            ordered.extend(matching);
            unordered = rest;
        }
        Ok(Ok(ordered))
    }

    fn operation_body(
        &self,
        operation: &'a Map<String, Json>,
    ) -> Result<Parsed<PlannedBody>, OpenApiError> {
        let Some(resolved) = is_record(resolve(self.document, operation.get("requestBody"))) else {
            return Ok(Ok((Vec::new(), None)));
        };
        let empty = Map::new();
        let content = is_record(resolved.get("content")).unwrap_or(&empty);
        let selected = content
            .iter()
            .find(|(media_type, _)| is_json_media_type(media_type));
        let selected = match selected {
            Some((media_type, Json::Object(entry))) => (media_type.clone(), entry.get("schema")),
            _ => {
                let declared = content.keys().cloned().collect::<Vec<_>>().join(", ");
                let declared = if declared.is_empty() {
                    "none".to_string()
                } else {
                    declared
                };
                return Ok(Err(format!(
                    "request body has no JSON content (declared: {declared})"
                )));
            }
        };
        let (media_type, selected_schema) = selected;
        let resolved_schema = resolve(self.document, selected_schema);
        let schema: Option<Json> = match resolved_schema {
            Some(value) if self.directional => {
                Some(self.directional_root(value, Direction::Request))
            }
            other => other.cloned(),
        };
        let required = resolved.get("required") == Some(&Json::Bool(true));
        let flattenable = schema.as_ref().and_then(|s| s.as_object()).filter(|s| {
            required
                && s.get("type") == Some(&Json::String("object".into()))
                && is_record(s.get("properties")).is_some()
                && s.get("additionalProperties") == Some(&Json::Bool(false))
                && s.get("nullable") != Some(&Json::Bool(true))
                && s.get("allOf").is_none()
                && s.get("anyOf").is_none()
                && s.get("oneOf").is_none()
        });
        let Some(schema) = flattenable else {
            return Ok(Ok((
                vec![PlannedField {
                    name: "body".into(),
                    location: InputLocation::Body,
                    required,
                    schema: self.project_schema(selected_schema, Direction::Request)?,
                    style: None,
                    explode: None,
                }],
                Some(Body {
                    required,
                    mode: BodyMode::Value,
                    media_type,
                }),
            )));
        };
        let required_properties: HashSet<&str> = as_array(schema.get("required"))
            .iter()
            .filter_map(|item| item.as_str())
            .collect();
        let mut fields = Vec::new();
        // Field schemas were already projected with the body as resolution root.
        for (name, value) in is_record(schema.get("properties")).unwrap_or(&empty) {
            fields.push(PlannedField {
                name: name.clone(),
                location: InputLocation::Body,
                required: required && required_properties.contains(name.as_str()),
                schema: self.normalize_schema(Some(value))?,
                style: None,
                explode: None,
            });
        }
        Ok(Ok((
            fields,
            Some(Body {
                required,
                mode: BodyMode::Object,
                media_type,
            }),
        )))
    }

    pub fn operation_input(
        &self,
        path_item: &'a Map<String, Json>,
        operation: &'a Map<String, Json>,
    ) -> Result<Parsed<OperationInput>, OpenApiError> {
        let parameters = match self.operation_parameters(path_item, operation)? {
            Ok(parameters) => parameters,
            Err(reason) => return Ok(Err(reason)),
        };
        let (body_fields, body) = match self.operation_body(operation)? {
            Ok(body) => body,
            Err(reason) => return Ok(Err(reason)),
        };
        let fields: Vec<PlannedField> = parameters.into_iter().chain(body_fields).collect();
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for field in &fields {
            *counts.entry(field.name.as_str()).or_default() += 1;
        }
        let conflicts: HashSet<String> = counts
            .into_iter()
            .filter(|(_, n)| *n > 1)
            .map(|(name, _)| name.to_string())
            .collect();
        let mut used: HashSet<String> = HashSet::new();
        let mut out = Vec::with_capacity(fields.len());
        for field in fields {
            let base = if conflicts.contains(&field.name) {
                format!("{}_{}", field.location.as_str(), field.name)
            } else {
                field.name.clone()
            };
            let mut index = 1;
            let input_name = loop {
                let candidate = if index == 1 {
                    base.clone()
                } else {
                    format!("{base}_{index}")
                };
                if !used.contains(&candidate) {
                    break candidate;
                }
                index += 1;
            };
            used.insert(input_name.clone());
            out.push(InputField {
                input_name,
                name: field.name,
                location: field.location,
                required: field.required,
                schema: field.schema,
                style: field.style,
                explode: field.explode,
            });
        }
        Ok(Ok(OperationInput { fields: out, body }))
    }

    fn successful_responses(
        &self,
        operation: &'a Map<String, Json>,
    ) -> Parsed<Vec<&'a Map<String, Json>>> {
        let Some(responses) = is_record(operation.get("responses")) else {
            return Ok(Vec::new());
        };
        let is_status = |s: &str| {
            s.len() == 3 && s.starts_with('2') && s.bytes().skip(1).all(|b| b.is_ascii_digit())
        };
        let mut numbered: Vec<(&String, &Json)> =
            responses.iter().filter(|(s, _)| is_status(s)).collect();
        numbered.sort_by(|a, b| a.0.cmp(b.0));
        let ranged = responses.iter().filter(|(s, _)| s.to_uppercase() == "2XX");
        let mut out = Vec::new();
        for (_, value) in numbered.into_iter().chain(ranged) {
            match is_record(resolve(self.document, Some(value))) {
                Some(resolved) if non_empty_string(resolved.get("$ref")).is_none() => {
                    out.push(resolved)
                }
                _ => return Err("successful response declaration is invalid or unresolved".into()),
            }
        }
        Ok(out)
    }

    pub fn operation_output(
        &self,
        operation: &'a Map<String, Json>,
        definitions: &Map<String, Json>,
    ) -> Result<Parsed<Option<Json>>, OpenApiError> {
        if operation.get("x-websocket") == Some(&Json::Bool(true)) {
            return Ok(Err("WebSocket operations are not supported".into()));
        }
        let responses = match self.successful_responses(operation) {
            Ok(responses) => responses,
            Err(reason) => return Ok(Err(reason)),
        };
        let streams = responses.iter().any(|response| {
            is_record(response.get("content")).is_some_and(|content| {
                content
                    .keys()
                    .any(|mt| normalize_media_type(mt) == "text/event-stream")
            })
        });
        if streams {
            return Ok(Err("SSE operations are not supported".into()));
        }
        let binary = responses.iter().any(|response| {
            is_record(response.get("content")).is_some_and(|content| {
                content
                    .iter()
                    .any(|(mt, value)| self.is_binary_media_type(mt, value))
            })
        });
        if binary {
            return Ok(Err("binary responses are not supported".into()));
        }
        let mut outcomes: Vec<Json> = Vec::new();
        for response in responses {
            let content = response.get("content");
            if content.is_some() && is_record(content).is_none() {
                return Ok(Ok(None));
            }
            let empty = Map::new();
            let content = is_record(content).unwrap_or(&empty);
            if content.is_empty() {
                outcomes.push(json!({"type": "null"}));
                continue;
            }
            for (media_type, value) in content {
                if !is_json_media_type(media_type) {
                    outcomes.push(json!({"type": "string"}));
                    continue;
                }
                let Some(schema) = is_record(Some(value)).and_then(|v| v.get("schema")) else {
                    return Ok(Ok(None));
                };
                outcomes.push(self.project_schema(Some(schema), Direction::Response)?);
            }
        }
        if outcomes.is_empty() {
            return Ok(Ok(None));
        }
        let schema = if outcomes.len() == 1 {
            outcomes.pop().expect("outcomes has exactly one element")
        } else {
            json!({ "anyOf": outcomes })
        };
        Ok(Ok(Some(with_definitions(schema, definitions))))
    }
}
