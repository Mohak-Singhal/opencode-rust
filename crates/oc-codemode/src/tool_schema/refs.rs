//! `$ref` resolution helpers: URI fragments, definition names and unresolved-reference scanning.

use super::obj;
use serde_json::{Map, Value as Json};
use std::collections::HashSet;

fn parse_uri_fragment(reference: &str) -> Option<Vec<String>> {
    let rest = reference.strip_prefix('#')?;
    let decoded = percent_decode(rest)?;
    if decoded.is_empty() {
        return Some(Vec::new());
    }
    let rest = decoded.strip_prefix('/')?;
    Some(
        rest.split('/')
            .map(|t| t.replace("~1", "/").replace("~0", "~"))
            .collect(),
    )
}

fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

pub(super) fn definition_name(reference: &str) -> Option<String> {
    let tokens = parse_uri_fragment(reference)?;
    if tokens.len() == 2 && (tokens[0] == "$defs" || tokens[0] == "definitions") {
        Some(tokens[1].clone())
    } else {
        None
    }
}

thread_local! {
    /// Set when rendering hits a construct upstream's renderer throws on (a non-string `$ref`); the whole rendering
    /// then becomes `unknown`, as upstream's try/catch does.
    static RENDER_FAILED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn ref_name(value: &Json) -> Option<String> {
    match value {
        Json::String(r) => definition_name(r),
        _ => {
            RENDER_FAILED.with(|f| f.set(true));
            None
        }
    }
}

pub(super) fn guarded(f: impl FnOnce() -> String) -> String {
    RENDER_FAILED.with(|flag| flag.set(false));
    let out = f();
    if RENDER_FAILED.with(|flag| flag.replace(false)) {
        "unknown".into()
    } else {
        out
    }
}

struct RefScan {
    /// Schemas proven to contain neither an unresolved reference nor a reference cycle. This is deliberately scoped
    /// to one top-level scan because the same schema node can be interpreted against different definition maps.
    clean: HashSet<usize>,
    cycles: usize,
}

impl RefScan {
    fn visit(
        &mut self,
        schema: &Json,
        definitions: &Map<String, Json>,
        seen: &mut HashSet<String>,
        visited: &mut HashSet<usize>,
    ) -> bool {
        let addr = schema as *const Json as usize;
        if visited.contains(&addr) {
            self.cycles += 1;
            return false;
        }
        if self.clean.contains(&addr) {
            return false;
        }

        visited.insert(addr);
        let cycles_before = self.cycles;
        let s = obj(schema);
        let mut unresolved = false;
        if let Some(Json::String(reference)) = s.get("$ref") {
            match definition_name(reference) {
                None => unresolved = true,
                Some(name) => match definitions.get(&name) {
                    None => unresolved = true,
                    Some(_) if seen.contains(&name) => unresolved = true,
                    Some(definition) => {
                        seen.insert(name.clone());
                        unresolved = self.visit(definition, definitions, seen, visited);
                        seen.remove(&name);
                    }
                },
            }
        } else if let Some(reference) = s.get("$ref")
            && !reference.is_null()
        {
            ref_name(reference);
            unresolved = true;
        }

        if !unresolved {
            let mut children: Vec<&Json> = Vec::new();
            for key in ["anyOf", "oneOf", "allOf"] {
                if let Some(Json::Array(items)) = s.get(key) {
                    children.extend(items.iter());
                }
            }
            if let Some(Json::Object(properties)) = s.get("properties") {
                children.extend(properties.values());
            }
            if let Some(items) = s.get("items") {
                children.push(items);
            }
            if let Some(additional @ Json::Object(_)) = s.get("additionalProperties") {
                children.push(additional);
            }
            unresolved = children
                .into_iter()
                .any(|child| self.visit(child, definitions, seen, visited));
        }

        visited.remove(&addr);
        if !unresolved && self.cycles == cycles_before {
            self.clean.insert(addr);
        }
        unresolved
    }
}

pub(super) fn has_unresolved_ref(schema: &Json, definitions: &Map<String, Json>) -> bool {
    RefScan {
        clean: HashSet::new(),
        cycles: 0,
    }
    .visit(
        schema,
        definitions,
        &mut HashSet::new(),
        &mut HashSet::new(),
    )
}
