//! Instruction sources (`core/instructions/index.ts`, `builtins.ts`, `instruction-discovery.ts`,
//! `skill/instructions.ts`, `session/instruction-entry.ts`).

use std::cmp::Ordering;

use serde_json::{Map, Value};
use sha2::Digest;

pub mod state;

mod environment;
mod files;
mod integrations;
mod skills;

pub use environment::{
    CwdDescription, cwd_instructions_source, date_source, environment_source,
    environment_source_with_cwd, js_date_string, js_platform, temp_dir_source,
};
pub use files::{File, discovery_source, unified_hunks};
pub use integrations::{
    agent_source, entry_source, machine_source, machine_source_for, mcp_source, mcp_summaries,
};
pub use skills::{SkillSummary, skill_source};

pub const REMOVED: &str = "removed";

pub enum Read {
    Value(Value),
    Unavailable,
    Removed,
}

type R1 = Box<dyn Fn(&Value) -> Option<String> + Send + Sync>;
type R2 = Box<dyn Fn(&Value, &Value) -> Option<String> + Send + Sync>;

pub struct Source {
    pub key: String,
    pub read: Read,
    pub initial: R1,
    pub changed: R2,
    pub removed: R1,
}

impl Source {
    pub fn new(
        key: impl Into<String>,
        read: Read,
        initial: impl Fn(&Value) -> Option<String> + Send + Sync + 'static,
        changed: impl Fn(&Value, &Value) -> Option<String> + Send + Sync + 'static,
        removed: Option<String>,
    ) -> Source {
        Source {
            key: key.into(),
            read,
            initial: Box::new(initial),
            changed: Box::new(changed),
            removed: Box::new(move |_| removed.clone()),
        }
    }
}

/// JavaScript `a.localeCompare(b)` (see [`oc_schema::collate`]).
pub fn locale_compare(a: &str, b: &str) -> Ordering {
    oc_schema::collate::locale_compare(a, b)
}

/// Format a JavaScript number without changing its JSON-compatible representation.
pub fn js_number(n: &serde_json::Number) -> String {
    if let Some(i) = n.as_i64() {
        return i.to_string();
    }
    if let Some(u) = n.as_u64() {
        return u.to_string();
    }
    let f = n.as_f64().unwrap_or(0.0);
    if !f.is_finite() {
        return "null".into();
    }
    if f == f.trunc() && f.abs() < 1e21 {
        return format!("{}", f as i128);
    }
    let s = format!("{f}");
    // Rust prints e.g. "1e-7" as "0.0000001"; JS uses exponent form below 1e-6.
    if f.abs() < 1e-6 || f.abs() >= 1e21 {
        let e = format!("{f:e}");
        return if e.contains("e-") {
            e
        } else {
            e.replace('e', "e+")
        };
    }
    s
}

/// Compare object keys using JavaScript's UTF-16 code-unit ordering.
fn utf16_cmp(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// Canonical JSON (keys sorted by UTF-16 code units).
pub fn canonical(v: &Value) -> String {
    match v {
        Value::Array(a) => format!(
            "[{}]",
            a.iter().map(canonical).collect::<Vec<_>>().join(",")
        ),
        Value::Object(o) => {
            let mut entries: Vec<(&String, &Value)> = o.iter().collect();
            entries.sort_by(|a, b| utf16_cmp(a.0, b.0));
            format!(
                "{{{}}}",
                entries
                    .iter()
                    .map(|(k, v)| format!(
                        "{}:{}",
                        serde_json::to_string(k)
                            .expect("serializing a plain derived type to JSON cannot fail"),
                        canonical(v)
                    ))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        }
        Value::Number(n) => js_number(n),
        other => serde_json::to_string(other)
            .expect("serializing a plain derived type to JSON cannot fail"),
    }
}

pub fn hash(v: &Value) -> String {
    hex::encode(sha2::Sha256::digest(canonical(v).as_bytes()))
}

pub struct Admission {
    pub delta: Map<String, Value>,
    pub blobs: Vec<(String, Value)>,
}

pub fn diff(
    sources: &[Source],
    previous: Option<&Map<String, Value>>,
) -> Result<Admission, String> {
    if previous.is_none() {
        let blocked: Vec<&str> = sources
            .iter()
            .filter(|s| matches!(s.read, Read::Unavailable))
            .map(|s| s.key.as_str())
            .collect();
        if !blocked.is_empty() {
            return Err(format!(
                "Instruction initialization blocked by unavailable sources: {}",
                blocked.join(", ")
            ));
        }
    }
    let mut delta = Map::new();
    let mut blobs = Vec::new();
    for s in sources {
        match &s.read {
            Read::Unavailable => {}
            Read::Removed => {
                if previous.is_some_and(|p| p.contains_key(&s.key)) {
                    delta.insert(s.key.clone(), Value::String(REMOVED.into()));
                }
            }
            Read::Value(v) => {
                let h = hash(v);
                if previous.and_then(|p| p.get(&s.key)).and_then(Value::as_str) == Some(h.as_str())
                {
                    continue;
                }
                delta.insert(s.key.clone(), Value::String(h.clone()));
                blobs.push((h, v.clone()));
            }
        }
    }
    Ok(Admission { delta, blobs })
}

pub fn render_initial(sources: &[Source], values: &Map<String, Value>) -> String {
    join(&render_initial_keyed(sources, values))
}

/// `renderInitial`: each source's rendered text, keyed so consumers can tell the sources apart
/// (`Instructions.Rendered`).
pub fn render_initial_keyed(
    sources: &[Source],
    values: &Map<String, Value>,
) -> Vec<(String, String)> {
    sources
        .iter()
        .filter_map(|s| {
            values
                .get(&s.key)
                .and_then(|v| (s.initial)(v))
                .map(|text| (s.key.clone(), text))
        })
        .collect()
}

/// `Instructions.join`: the text models see for rendered sources.
pub fn join(rendered: &[(String, String)]) -> String {
    rendered
        .iter()
        .map(|(_, text)| text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// `delta` maps key → `Some(current)` or `None` (removed).
pub fn render_update(
    sources: &[Source],
    previous: &Map<String, Value>,
    delta: &[(String, Option<Value>)],
) -> String {
    sources
        .iter()
        .filter_map(|s| {
            let (_, cur) = delta.iter().find(|(k, _)| k == &s.key)?;
            match cur {
                None => previous.get(&s.key).and_then(|p| (s.removed)(p)),
                Some(c) => match previous.get(&s.key) {
                    Some(p) => (s.changed)(p, c),
                    None => (s.initial)(c),
                },
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// `diffByKey`
pub fn diff_by_key<'a, A>(
    previous: &'a [A],
    current: &'a [A],
    key: impl Fn(&A) -> String,
    changed: impl Fn(&A, &A) -> bool,
) -> (Vec<&'a A>, Vec<&'a A>, Vec<(&'a A, &'a A)>) {
    let added = current
        .iter()
        .filter(|c| !previous.iter().any(|p| key(p) == key(c)))
        .collect();
    let removed = previous
        .iter()
        .filter(|p| !current.iter().any(|c| key(c) == key(p)))
        .collect();
    let ch = current
        .iter()
        .filter_map(|c| {
            previous
                .iter()
                .find(|p| key(p) == key(c))
                .filter(|p| changed(p, c))
                .map(|p| (p, c))
        })
        .collect();
    (added, removed, ch)
}

#[cfg(test)]
mod tests;
