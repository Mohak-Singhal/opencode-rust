//! Union member selection and checks.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::Value;

use super::{
    Issue, Seg, check, deref, is_empty_object, literal, literals, mismatch, runtime_type,
    same_literal, type_of,
};

/// Runtime types a member can accept (`getCandidateTypes`).
fn candidate_types(schema: &Value) -> Vec<&'static str> {
    const ALL: [&str; 6] = ["null", "string", "number", "boolean", "object", "array"];
    let (schema, _) = deref(schema);
    if let Some(members) = schema.get("anyOf").and_then(Value::as_array) {
        let mut out: Vec<&'static str> = Vec::new();
        for m in members {
            for t in candidate_types(m) {
                if !out.contains(&t) {
                    out.push(t);
                }
            }
        }
        return out;
    }
    if let Some(l) = literal(schema) {
        return vec![runtime_type(l)];
    }
    if let Some(ls) = literals(schema) {
        let mut out: Vec<&'static str> = Vec::new();
        for l in ls {
            let t = runtime_type(l);
            if !out.contains(&t) {
                out.push(t);
            }
        }
        return out;
    }
    match type_of(schema) {
        Some("string") => vec!["string"],
        Some("number") | Some("integer") => vec!["number"],
        Some("boolean") => vec!["boolean"],
        Some("null") => vec!["null"],
        Some("array") => vec!["array"],
        Some("object") if is_empty_object(schema) => {
            vec!["string", "number", "boolean", "object", "array"]
        }
        Some("object") => vec!["object"],
        _ => ALL.to_vec(),
    }
}

/// Discriminator sentinels of a member (`collectSentinels`): required single-literal properties.
fn sentinels(schema: &Value) -> Vec<(String, Value)> {
    let (schema, _) = deref(schema);
    if let Some(members) = schema.get("anyOf").and_then(Value::as_array) {
        let all: Vec<Vec<(String, Value)>> = members.iter().map(sentinels).collect();
        let Some(first) = all.first() else {
            return vec![];
        };
        return first
            .iter()
            .filter(|(k, l)| {
                all.iter()
                    .all(|m| m.iter().any(|(k2, l2)| k2 == k && same_literal(l, l2)))
            })
            .cloned()
            .collect();
    }
    if type_of(schema) != Some("object") {
        return vec![];
    }
    let required: BTreeSet<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|r| r.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut out = Vec::new();
    for (key, prop) in schema
        .get("properties")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        if !required.contains(key.as_str()) {
            continue;
        }
        let (prop, _) = deref(prop);
        if prop.get("anyOf").is_none()
            && let Some(l) = literal(prop)
        {
            out.push((key.clone(), l.clone()));
        }
    }
    out
}

/// `getCandidateIndex(types)(input, false)`.
fn candidates(members: &[Value], v: &Value) -> Vec<usize> {
    let rt = runtime_type(v);
    let mut literal_of: Vec<Option<&Value>> = Vec::with_capacity(members.len());
    let mut only_literals = true;
    // key -> (literal -> members, all members owning the key)
    type SentinelMap = BTreeMap<String, (Vec<(Value, BTreeSet<usize>)>, BTreeSet<usize>)>;
    let mut by_sentinel: SentinelMap = BTreeMap::new();
    let mut sentinel_count = 0usize;
    let mut otherwise: HashMap<&'static str, Vec<usize>> = HashMap::new();
    let mut has_otherwise = false;
    for (i, m) in members.iter().enumerate() {
        let (resolved, _) = deref(m);
        let lit = if resolved.get("anyOf").is_none() {
            literal(resolved)
        } else {
            None
        };
        literal_of.push(lit);
        if lit.is_none() {
            only_literals = false;
        }
        let s = sentinels(m);
        if !s.is_empty() {
            sentinel_count += 1;
            for (key, l) in s {
                let entry = by_sentinel.entry(key).or_default();
                entry.1.insert(i);
                match entry.0.iter_mut().find(|(x, _)| same_literal(x, &l)) {
                    Some((_, set)) => {
                        set.insert(i);
                    }
                    None => entry.0.push((l, BTreeSet::from([i]))),
                }
            }
        } else {
            has_otherwise = true;
            for t in candidate_types(m) {
                otherwise.entry(t).or_default().push(i);
            }
        }
    }
    let fallback = |t: &str| otherwise.get(t).cloned().unwrap_or_default();
    if only_literals && !members.is_empty() {
        return (0..members.len())
            .filter(|&i| literal_of[i].is_some_and(|l| same_literal(l, v)))
            .collect();
    }
    let lookup = |values: &Vec<(Value, BTreeSet<usize>)>, x: &Value| -> Option<BTreeSet<usize>> {
        values
            .iter()
            .find(|(l, _)| same_literal(l, x))
            .map(|(_, s)| s.clone())
    };
    if by_sentinel.len() == 1 && !has_otherwise {
        let (key, (values, _)) = by_sentinel
            .iter()
            .next()
            .expect("by_sentinel.len() == 1 was checked above");
        if let Some(obj) = v.as_object()
            && let Some(x) = obj.get(key)
        {
            return lookup(values, x)
                .map(|s| s.into_iter().collect())
                .unwrap_or_default();
        }
        return vec![];
    }
    if !by_sentinel.is_empty() {
        let Some(obj) = v.as_object() else {
            return fallback(rt);
        };
        let common = by_sentinel
            .iter()
            .filter(|(_, (_, all))| all.len() == sentinel_count)
            .max_by_key(|(_, (values, _))| values.len());
        let mut selected: BTreeSet<usize> = fallback(rt).into_iter().collect();
        let mut direct: Option<&String> = None;
        if let Some((key, (values, _))) = common
            && let Some(x) = obj.get(key)
        {
            match lookup(values, x) {
                None => return fallback(rt),
                Some(m) => selected.extend(m),
            }
            direct = Some(key);
        }
        if direct.is_none() {
            for (key, (values, _)) in &by_sentinel {
                if let Some(x) = obj.get(key)
                    && let Some(m) = lookup(values, x)
                {
                    selected.extend(m);
                }
            }
        }
        for (key, (values, all)) in &by_sentinel {
            if Some(key) == direct {
                continue;
            }
            if let Some(x) = obj.get(key) {
                let m = lookup(values, x).unwrap_or_default();
                selected.retain(|i| !all.contains(i) || m.contains(i));
            }
        }
        return selected.into_iter().collect();
    }
    fallback(rt)
        .into_iter()
        .filter(|&i| literal_of[i].is_none_or(|l| same_literal(l, v)))
        .collect()
}

pub(super) fn check_union(
    schema: &Value,
    name: Option<&str>,
    members: &[Value],
    v: &Value,
    path: &mut Vec<Seg>,
) -> Result<(), Issue> {
    let picked = candidates(members, v);
    match picked.len() {
        0 => Err(mismatch(path, schema, name)),
        1 => check(&members[picked[0]], None, v, path),
        _ => {
            let mut issues = Vec::new();
            for i in picked {
                match check(&members[i], None, v, path) {
                    Ok(()) => return Ok(()),
                    Err(e) => issues.extend(e),
                }
            }
            Err(issues)
        }
    }
}
