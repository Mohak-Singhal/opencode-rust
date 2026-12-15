//! Scope collection for program scanning (split from `scan` for size):
//! entered-node scopes and declared-name collection over AST containers.

use std::collections::HashSet;

use serde_json::Value;

use super::{field, is_node, kind};

pub(super) fn enter_node_scope(node: &Value) -> Option<HashSet<String>> {
    match kind(node) {
        "FunctionDeclaration" | "FunctionExpression" | "ArrowFunctionExpression" => {
            let mut names = HashSet::new();
            if let Some(id) = field(node, "id")
                && let Some(name) = id.get("name").and_then(Value::as_str)
            {
                names.insert(name.to_string());
            }
            for param in node
                .get("params")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                collect_pattern(param, &mut names);
            }
            if let Some(body) = field(node, "body")
                && kind(body) == "BlockStatement"
            {
                names.extend(collect_scope(body, true));
            }
            Some(names)
        }
        "BlockStatement" => Some(collect_scope(node, false)),
        "CatchClause" => {
            let mut names = HashSet::new();
            if let Some(param) = field(node, "param") {
                collect_pattern(param, &mut names);
            }
            Some(names)
        }
        "ForStatement" => {
            let init = field(node, "init")?;
            if kind(init) != "VariableDeclaration"
                || init.get("kind").and_then(Value::as_str) == Some("var")
            {
                return None;
            }
            Some(declared(init))
        }
        "ForInStatement" | "ForOfStatement" => {
            let left = field(node, "left")?;
            if kind(left) != "VariableDeclaration"
                || left.get("kind").and_then(Value::as_str) == Some("var")
            {
                return None;
            }
            Some(declared(left))
        }
        _ => None,
    }
}

pub(super) fn declared(declaration: &Value) -> HashSet<String> {
    let mut names = HashSet::new();
    for decl in declaration
        .get("declarations")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(id) = field(decl, "id") {
            collect_pattern(id, &mut names);
        }
    }
    names
}

pub(super) fn collect_scope(container: &Value, include_var: bool) -> HashSet<String> {
    let mut names = HashSet::new();
    let body = container
        .get("body")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for statement in &body {
        match kind(statement) {
            "ImportDeclaration" => {
                for specifier in statement
                    .get("specifiers")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if let Some(name) = field(specifier, "local")
                        .and_then(|l| l.get("name"))
                        .and_then(Value::as_str)
                    {
                        names.insert(name.to_string());
                    }
                }
            }
            "FunctionDeclaration" | "ClassDeclaration" => {
                if let Some(name) = field(statement, "id")
                    .and_then(|id| id.get("name"))
                    .and_then(Value::as_str)
                {
                    names.insert(name.to_string());
                }
            }
            "VariableDeclaration"
                if include_var || statement.get("kind").and_then(Value::as_str) != Some("var") =>
            {
                names.extend(declared(statement));
            }
            _ => {}
        }
    }
    if include_var {
        for statement in &body {
            collect_nested_vars(statement, &mut names);
        }
    }
    names
}

pub(super) fn collect_nested_vars(node: &Value, names: &mut HashSet<String>) {
    if !is_node(node) {
        return;
    }
    if matches!(
        kind(node),
        "FunctionDeclaration" | "FunctionExpression" | "ArrowFunctionExpression"
    ) {
        return;
    }
    if kind(node) == "VariableDeclaration"
        && node.get("kind").and_then(Value::as_str) == Some("var")
    {
        names.extend(declared(node));
    }
    let Value::Object(map) = node else { return };
    for (key, value) in map {
        if matches!(key.as_str(), "type" | "start" | "end" | "loc" | "range") {
            continue;
        }
        match value {
            Value::Array(items) => items
                .iter()
                .for_each(|item| collect_nested_vars(item, names)),
            other => collect_nested_vars(other, names),
        }
    }
}

pub(super) fn collect_pattern(pattern: &Value, names: &mut HashSet<String>) {
    match kind(pattern) {
        "Identifier" => {
            if let Some(name) = pattern.get("name").and_then(Value::as_str) {
                names.insert(name.to_string());
            }
        }
        "AssignmentPattern" => {
            if let Some(left) = field(pattern, "left") {
                collect_pattern(left, names);
            }
        }
        "RestElement" => {
            if let Some(argument) = field(pattern, "argument") {
                collect_pattern(argument, names);
            }
        }
        "ArrayPattern" => {
            for element in pattern
                .get("elements")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if !element.is_null() {
                    collect_pattern(element, names);
                }
            }
        }
        "ObjectPattern" => {
            for prop in pattern
                .get("properties")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                match kind(prop) {
                    "RestElement" => {
                        if let Some(argument) = field(prop, "argument") {
                            collect_pattern(argument, names);
                        }
                    }
                    "Property" => {
                        if let Some(value) = field(prop, "value") {
                            collect_pattern(value, names);
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}
