//! Array and object checks.

use std::collections::BTreeSet;

use serde_json::Value;

use super::{Issue, Seg, check, issue, mismatch};

pub(super) fn check_array(
    schema: &Value,
    name: Option<&str>,
    v: &Value,
    path: &mut Vec<Seg>,
) -> Result<(), Issue> {
    let Some(items) = v.as_array() else {
        return Err(mismatch(path, schema, name));
    };
    // `prefixItems` are tuple elements (`Schema.NonEmptyArray` exports `[X, ...X[]]` with
    // minItems): a required element that is absent is a `Missing key` at its index.
    let prefix = schema.get("prefixItems").and_then(Value::as_array);
    let min_items = schema.get("minItems").and_then(Value::as_u64).unwrap_or(0) as usize;
    for (i, element) in prefix.into_iter().flatten().enumerate() {
        path.push(Seg::Index(i));
        let r = match items.get(i) {
            None if i < min_items => Err(issue(path, "Missing key".into())),
            None => Ok(()),
            Some(x) => check(element, None, x, path),
        };
        path.pop();
        r?;
    }
    let skip = prefix.map_or(0, Vec::len);
    if let Some(item) = schema.get("items") {
        for (i, x) in items.iter().enumerate().skip(skip) {
            path.push(Seg::Index(i));
            let r = check(item, None, x, path);
            path.pop();
            r?;
        }
    }
    if let Some(min) = schema.get("minItems").and_then(Value::as_u64)
        && prefix.is_none()
        && (items.len() as u64) < min
    {
        return Err(issue(
            path,
            format!("Expected a value with a length of at least {min}"),
        ));
    }
    if let Some(max) = schema.get("maxItems").and_then(Value::as_u64)
        && (items.len() as u64) > max
    {
        return Err(issue(
            path,
            format!("Expected a value with a length of at most {max}"),
        ));
    }
    Ok(())
}

pub(super) fn check_object(
    schema: &Value,
    name: Option<&str>,
    v: &Value,
    path: &mut Vec<Seg>,
) -> Result<(), Issue> {
    let Some(obj) = v.as_object() else {
        return Err(mismatch(path, schema, name));
    };
    let required: BTreeSet<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|r| r.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let props = schema.get("properties").and_then(Value::as_object);
    for (key, prop) in props.into_iter().flatten() {
        match obj.get(key) {
            None if required.contains(key.as_str()) => {
                path.push(Seg::Key(key.clone()));
                let e = issue(path, "Missing key".into());
                path.pop();
                return Err(e);
            }
            None => {}
            Some(x) => {
                path.push(Seg::Key(key.clone()));
                let r = check(prop, None, x, path);
                path.pop();
                r?;
            }
        }
    }
    if let Some(extra) = schema.get("additionalProperties").filter(|a| a.is_object()) {
        for (key, x) in obj {
            if props.is_some_and(|p| p.contains_key(key)) {
                continue;
            }
            path.push(Seg::Key(key.clone()));
            let r = check(extra, None, x, path);
            path.pop();
            r?;
        }
    }
    Ok(())
}
