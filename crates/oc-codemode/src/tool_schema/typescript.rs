//! TypeScript rendering of JSON Schema nodes: refs, alternatives, objects and literals.

use super::doc::jsdoc;
use super::refs::{has_unresolved_ref, ref_name};
use super::{
    effect_number_sentinel, is_effect_empty_struct, is_truthy, obj, render_key, render_literal,
    type_str,
};
use serde_json::{Map, Value as Json};
use std::collections::HashSet;

fn intersection(members: Vec<String>) -> String {
    let concrete: Vec<String> = members.into_iter().filter(|m| m != "unknown").collect();
    match concrete.len() {
        0 => "unknown".into(),
        1 => concrete
            .into_iter()
            .next()
            .expect("concrete has exactly one element"),
        _ => concrete
            .iter()
            .map(|m| {
                if m.contains(" | ") {
                    format!("({m})")
                } else {
                    m.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" & "),
    }
}

const MAX_RENDER_DEPTH: usize = 8;

#[derive(Clone)]
pub(super) struct Ctx {
    pub(super) definitions: Map<String, Json>,
    pub(super) pretty: bool,
}

fn without(schema: &Map<String, Json>, keys: &[&str]) -> Json {
    let mut m = schema.clone();
    for k in keys {
        m.shift_remove(*k);
    }
    Json::Object(m)
}

fn with_type(schema: &Map<String, Json>, t: Json) -> Json {
    let mut m = schema.clone();
    m.insert("type".into(), t);
    Json::Object(m)
}

/// Entries of a JSON object in JavaScript property order (integer-like keys first).
pub(super) fn js_entries(map: &Map<String, Json>) -> Vec<(&String, &Json)> {
    let mut ints: Vec<(usize, &String, &Json)> = Vec::new();
    let mut rest: Vec<(&String, &Json)> = Vec::new();
    for (k, v) in map {
        match crate::object::parse_array_index(&crate::value::JsStr::from(k.as_str())) {
            Some(i) => ints.push((i, k, v)),
            None => rest.push((k, v)),
        }
    }
    ints.sort_by_key(|(i, _, _)| *i);
    ints.into_iter()
        .map(|(_, k, v)| (k, v))
        .chain(rest)
        .collect()
}

pub(super) fn render(schema: &Json, ctx: &Ctx, depth: usize, seen: &HashSet<String>) -> String {
    if depth > MAX_RENDER_DEPTH {
        return "unknown".into();
    }
    let s = obj(schema);
    let nested_owned;
    let nested = if s.contains_key("definitions") || s.contains_key("$defs") {
        let mut defs = ctx.definitions.clone();
        for key in ["definitions", "$defs"] {
            if let Some(Json::Object(d)) = s.get(key) {
                for (k, v) in d {
                    defs.insert(k.clone(), v.clone());
                }
            }
        }
        nested_owned = Ctx {
            definitions: defs,
            pretty: ctx.pretty,
        };
        &nested_owned
    } else {
        ctx
    };
    if is_truthy(s.get("$ref")) {
        return render_ref(s, nested, depth, seen);
    }
    if let Some(c) = s.get("const") {
        return render_literal(c);
    }
    if let Some(e) = s.get("enum")
        && is_truthy(Some(e))
    {
        return match e {
            Json::Array(values) => values
                .iter()
                .map(render_literal)
                .collect::<Vec<_>>()
                .join(" | "),
            _ => String::new(),
        };
    }
    let alternatives = match s.get("anyOf") {
        Some(Json::Null) | None => s.get("oneOf").filter(|v| !v.is_null()),
        some => some,
    };
    if let Some(alternatives) = alternatives {
        return render_alternatives(alternatives, s, nested, depth, seen);
    }
    if let Some(all) = s.get("allOf")
        && is_truthy(Some(all))
    {
        let items: Vec<Json> = match all {
            Json::Array(a) => a.clone(),
            _ => Vec::new(),
        };
        if items
            .iter()
            .any(|i| has_unresolved_ref(i, &nested.definitions))
        {
            return "unknown".into();
        }
        let mut members = vec![render(&without(s, &["allOf"]), nested, depth + 1, seen)];
        members.extend(items.iter().map(|i| render(i, nested, depth + 1, seen)));
        return intersection(members);
    }
    if let Some(Json::Array(types)) = s.get("type") {
        return types
            .iter()
            .map(|t| render(&with_type(s, t.clone()), nested, depth + 1, seen))
            .collect::<Vec<_>>()
            .join(" | ");
    }
    match type_str(s) {
        Some("string") => return "string".into(),
        Some("number" | "integer") => return "number".into(),
        Some("boolean") => return "boolean".into(),
        Some("null") => return "null".into(),
        Some("array") => {
            let empty = Json::Object(Map::new());
            let items = s.get("items").filter(|v| !v.is_null()).unwrap_or(&empty);
            return format!("Array<{}>", render(items, nested, depth + 1, seen));
        }
        _ => {}
    }
    if type_str(s) == Some("object") || is_truthy(s.get("properties")) {
        return render_object(s, nested, depth, seen);
    }
    if is_effect_empty_struct(schema) {
        return "{}".into();
    }
    "unknown".into()
}

fn render_ref(s: &Map<String, Json>, nested: &Ctx, depth: usize, seen: &HashSet<String>) -> String {
    let name = s.get("$ref").and_then(ref_name);
    let Some(name) = name else {
        return "unknown".into();
    };
    let Some(def) = nested.definitions.get(&name).cloned() else {
        return "unknown".into();
    };
    if seen.contains(&name) {
        return "unknown".into();
    }
    let mut seen2 = seen.clone();
    seen2.insert(name);
    return intersection(vec![
        render(&def, nested, depth, &seen2),
        render(&without(s, &["$ref"]), nested, depth + 1, seen),
    ]);
}

fn render_alternatives(
    alternatives: &Json,
    s: &Map<String, Json>,
    nested: &Ctx,
    depth: usize,
    seen: &HashSet<String>,
) -> String {
    let mut items: Vec<Json> = match alternatives {
        Json::Array(a) => a.clone(),
        _ => Vec::new(),
    };
    if items.iter().any(|i| type_str(obj(i)) == Some("number")) {
        items.retain(|i| !effect_number_sentinel(obj(i)));
    }
    if items.iter().any(|i| type_str(obj(i)) == Some("number"))
        && items
            .iter()
            .all(|i| type_str(obj(i)) == Some("number") || effect_number_sentinel(obj(i)))
    {
        return "number".into();
    }
    if items.len() == 2
        && type_str(obj(&items[0])) == Some("object")
        && !obj(&items[0]).contains_key("properties")
        && type_str(obj(&items[1])) == Some("array")
        && !obj(&items[1]).contains_key("items")
    {
        return "{}".into();
    }
    let members: Vec<String> = items
        .iter()
        .map(|i| render(i, nested, depth + 1, seen))
        .collect();
    if members.iter().any(|m| m == "unknown") {
        return "unknown".into();
    }
    return intersection(vec![
        members.join(" | "),
        render(&without(s, &["anyOf", "oneOf"]), nested, depth + 1, seen),
    ]);
}

fn render_object(
    s: &Map<String, Json>,
    nested: &Ctx,
    depth: usize,
    seen: &HashSet<String>,
) -> String {
    let required: HashSet<String> = match s.get("required") {
        Some(Json::Array(r)) => r
            .iter()
            .filter_map(|x| x.as_str().map(String::from))
            .collect(),
        _ => HashSet::new(),
    };
    let empty = Map::new();
    let props = match s.get("properties") {
        Some(Json::Object(p)) => p,
        _ => &empty,
    };
    let properties = js_entries(props);
    let index_type = match s.get("additionalProperties") {
        Some(ap @ Json::Object(_)) => Some(render(ap, nested, depth + 1, seen)),
        _ => None,
    };
    let field = |name: &String, value: &Json| {
        format!(
            "{}{}: {}",
            render_key(name),
            if required.contains(name) { "" } else { "?" },
            render(value, nested, depth + 1, seen)
        )
    };
    if !nested.pretty {
        let mut fields: Vec<String> = properties.iter().map(|(n, v)| field(n, v)).collect();
        if let Some(t) = &index_type {
            fields.push(format!("[key: string]: {t}"));
        }
        return if fields.is_empty() {
            "{}".into()
        } else {
            format!("{{ {} }}", fields.join("; "))
        };
    }
    if properties.is_empty() && index_type.is_none() {
        return "{}".into();
    }
    let pad = "  ".repeat(depth + 1);
    let mut lines: Vec<String> = properties
        .iter()
        .map(|(n, v)| format!("{}{}{},", jsdoc(v, &pad), pad, field(n, v)))
        .collect();
    if let Some(t) = &index_type {
        lines.push(format!("{pad}[key: string]: {t},"));
    }
    return format!("{{\n{}\n{}}}", lines.join("\n"), "  ".repeat(depth));
}
