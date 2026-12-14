//! Directional projection: hiding `readOnly` properties from requests and `writeOnly` properties from responses,
//! with cycle-safe caching per direction, and schema normalization.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use serde_json::{Map, Value as Json};

use super::{Spec, as_array, is_record, non_empty_string, resolve_pointer};
use crate::openapi::json_schema::{from_schema_open_api_3_0, from_schema_open_api_3_1};
use crate::openapi::types::OpenApiError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Direction {
    Request,
    Response,
}

impl Direction {
    fn hidden_keyword(self) -> &'static str {
        match self {
            Direction::Request => "readOnly",
            Direction::Response => "writeOnly",
        }
    }
}

#[derive(Clone, Copy)]
struct Resource<'a> {
    value: &'a Json,
    root: &'a Json,
}

fn address(value: &Json) -> usize {
    value as *const Json as usize
}

/// Memoized results per schema object; `pending` holds the discovery index of schemas whose strongly connected
/// component is unresolved.
struct Solver<T> {
    values: HashMap<usize, T>,
    pending: HashMap<usize, usize>,
    stack: Vec<usize>,
}

impl<T> Default for Solver<T> {
    fn default() -> Self {
        Solver {
            values: HashMap::new(),
            pending: HashMap::new(),
            stack: Vec::new(),
        }
    }
}

#[derive(Default)]
pub(super) struct DirectionCache {
    hidden: RefCell<Solver<bool>>,
    names: RefCell<Solver<Rc<HashSet<String>>>>,
}

/// Tarjan's strongly connected components: cycle members all reach the same declarations, so the component root's
/// value is final for every member. Only resolved components are cached.
fn solve_cycles<T: Clone>(
    solver: &RefCell<Solver<T>>,
    key: usize,
    provisional: T,
    scope: &mut usize,
    compute: impl FnOnce(&mut usize) -> T,
) -> T {
    {
        let s = solver.borrow();
        if let Some(cached) = s.values.get(&key) {
            return cached.clone();
        }
        if let Some(&pending) = s.pending.get(&key) {
            *scope = (*scope).min(pending);
            return provisional;
        }
    }
    let (index, base) = {
        let mut s = solver.borrow_mut();
        let index = s.pending.len();
        let base = s.stack.len();
        s.pending.insert(key, index);
        s.stack.push(key);
        (index, base)
    };
    let mut inner = usize::MAX;
    let value = compute(&mut inner);
    if inner < index {
        *scope = (*scope).min(inner);
        return value;
    }
    let mut s = solver.borrow_mut();
    let members: Vec<usize> = s.stack.drain(base..).collect();
    for member in members {
        s.pending.remove(&member);
        s.values.insert(member, value.clone());
    }
    value
}

const NESTED_SCHEMAS: [&str; 6] = [
    "items",
    "additionalProperties",
    "unevaluatedProperties",
    "propertyNames",
    "then",
    "else",
];
const NESTED_SCHEMA_LISTS: [&str; 3] = ["anyOf", "oneOf", "prefixItems"];
const NESTED_SCHEMA_MAPS: [&str; 4] = [
    "patternProperties",
    "dependentSchemas",
    "$defs",
    "definitions",
];

pub(super) fn contains_directional(value: &Json) -> bool {
    match value {
        Json::Array(items) => items.iter().any(contains_directional),
        Json::Object(map) => {
            map.get("readOnly") == Some(&Json::Bool(true))
                || map.get("writeOnly") == Some(&Json::Bool(true))
                || map.values().any(contains_directional)
        }
        _ => false,
    }
}

impl<'a> Spec<'a> {
    fn cache(&self, direction: Direction) -> &DirectionCache {
        match direction {
            Direction::Request => &self.request,
            Direction::Response => &self.response,
        }
    }

    /// Resolves one `$ref` hop. Local `$defs`/`definitions` pointers resolve against the schema being projected,
    /// other pointers rebase onto the target.
    fn resolve_resource(&self, resource: Resource<'a>) -> Resource<'a> {
        let Some(map) = is_record(Some(resource.value)) else {
            return resource;
        };
        let Some(reference) = non_empty_string(map.get("$ref")) else {
            return resource;
        };
        if !reference.starts_with("#/") {
            return resource;
        }
        let local = reference.starts_with("#/$defs/") || reference.starts_with("#/definitions/");
        match resolve_pointer(if local { resource.root } else { self.document }, reference) {
            None => resource,
            Some(target) => Resource {
                value: target,
                root: if local { resource.root } else { target },
            },
        }
    }

    fn is_hidden(&self, resource: Resource<'a>, direction: Direction, scope: &mut usize) -> bool {
        let Some(map) = is_record(Some(resource.value)) else {
            return false;
        };
        if map.get(direction.hidden_keyword()) == Some(&Json::Bool(true)) {
            return true;
        }
        solve_cycles(
            &self.cache(direction).hidden,
            address(resource.value),
            false,
            scope,
            |inner| {
                let target = self.resolve_resource(resource);
                for item in as_array(map.get("allOf")) {
                    if self.is_hidden(
                        Resource {
                            value: item,
                            root: resource.root,
                        },
                        direction,
                        inner,
                    ) {
                        return true;
                    }
                }
                !std::ptr::eq(target.value, resource.value)
                    && self.is_hidden(target, direction, inner)
            },
        )
    }

    /// Hidden property names declared by a schema itself or inherited through `$ref` and `allOf` composition.
    fn hidden_names(
        &self,
        resource: Resource<'a>,
        direction: Direction,
        scope: &mut usize,
    ) -> Rc<HashSet<String>> {
        let Some(map) = is_record(Some(resource.value)) else {
            return Rc::new(HashSet::new());
        };
        solve_cycles(
            &self.cache(direction).names,
            address(resource.value),
            Rc::new(HashSet::new()),
            scope,
            |inner| {
                let mut names = HashSet::new();
                if let Some(properties) = is_record(map.get("properties")) {
                    for (name, property) in properties {
                        let mut fresh = usize::MAX;
                        if self.is_hidden(
                            Resource {
                                value: property,
                                root: resource.root,
                            },
                            direction,
                            &mut fresh,
                        ) {
                            names.insert(name.clone());
                        }
                    }
                }
                for item in as_array(map.get("allOf")) {
                    names.extend(
                        self.hidden_names(
                            Resource {
                                value: item,
                                root: resource.root,
                            },
                            direction,
                            inner,
                        )
                        .iter()
                        .cloned(),
                    );
                }
                let target = self.resolve_resource(resource);
                if !std::ptr::eq(target.value, resource.value) {
                    names.extend(self.hidden_names(target, direction, inner).iter().cloned());
                }
                Rc::new(names)
            },
        )
    }

    fn directional_schema(
        &self,
        resource: Resource<'a>,
        direction: Direction,
        excluded: &HashSet<String>,
    ) -> Json {
        let Some(map) = is_record(Some(resource.value)) else {
            return resource.value.clone();
        };
        let mut hidden = excluded.clone();
        let mut fresh = usize::MAX;
        hidden.extend(
            self.hidden_names(resource, direction, &mut fresh)
                .iter()
                .cloned(),
        );
        let none = HashSet::new();
        let project = |item: &'a Json, inherited: &HashSet<String>| {
            self.directional_schema(
                Resource {
                    value: item,
                    root: resource.root,
                },
                direction,
                inherited,
            )
        };
        let mut out = Map::new();
        for (key, item) in map {
            let k = key.as_str();
            let value = match item {
                Json::Object(properties) if k == "properties" => Json::Object(
                    properties
                        .iter()
                        .filter(|(name, _)| !hidden.contains(*name))
                        .map(|(name, property)| (name.clone(), project(property, &none)))
                        .collect(),
                ),
                Json::Array(names) if k == "required" => Json::Array(
                    names
                        .iter()
                        .filter(|n| !matches!(n, Json::String(s) if hidden.contains(s)))
                        .cloned()
                        .collect(),
                ),
                Json::Array(entries) if k == "allOf" => Json::Array(
                    entries
                        .iter()
                        .map(|entry| project(entry, &hidden))
                        .collect(),
                ),
                _ if NESTED_SCHEMAS.contains(&k) => project(item, &none),
                Json::Array(entries) if NESTED_SCHEMA_LISTS.contains(&k) => {
                    Json::Array(entries.iter().map(|entry| project(entry, &none)).collect())
                }
                Json::Object(entries) if NESTED_SCHEMA_MAPS.contains(&k) => Json::Object(
                    entries
                        .iter()
                        .map(|(name, entry)| (name.clone(), project(entry, &none)))
                        .collect(),
                ),
                _ => item.clone(),
            };
            out.insert(key.clone(), value);
        }
        Json::Object(out)
    }

    pub(super) fn directional_root(&self, value: &'a Json, direction: Direction) -> Json {
        self.directional_schema(Resource { value, root: value }, direction, &HashSet::new())
    }

    pub fn normalize_schema(&self, value: Option<&Json>) -> Result<Json, OpenApiError> {
        let Some(map) = is_record(value) else {
            return Ok(Json::Object(Map::new()));
        };
        let (mut schema, definitions) = if self.open_api_3_0 {
            from_schema_open_api_3_0(map).map_err(|message| OpenApiError {
                name: "Error".into(),
                message,
            })?
        } else {
            from_schema_open_api_3_1(map)
        };
        if !definitions.is_empty() {
            schema.insert("$defs".into(), Json::Object(definitions));
        }
        Ok(Json::Object(schema))
    }

    pub(super) fn project_schema(
        &self,
        value: Option<&'a Json>,
        direction: Direction,
    ) -> Result<Json, OpenApiError> {
        match value {
            Some(value) if self.directional => {
                self.normalize_schema(Some(&self.directional_root(value, direction)))
            }
            other => self.normalize_schema(other),
        }
    }
}
