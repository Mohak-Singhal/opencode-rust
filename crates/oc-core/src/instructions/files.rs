//! Discovered instruction files: the `File` record, its unified diff and the discovery source.

use serde_json::Value;

use super::{Read, Source, diff_by_key};

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct File {
    pub path: String,
    pub content: String,
}

fn render_files(files: &[File]) -> String {
    files
        .iter()
        .map(|f| format!("Instructions from: {}\n{}", f.path, f.content))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// jsdiff `createPatch(...)` body from the first `@@`, trailing whitespace trimmed.
pub fn unified_hunks(before: &str, after: &str) -> String {
    let diff = similar::TextDiff::from_lines(before, after);
    let mut out = String::new();
    for hunk in diff.unified_diff().context_radius(3).iter_hunks() {
        out.push_str(&hunk.to_string());
    }
    out.trim_end().to_string()
}

/// AGENTS.md discovery source; `files = None` → unavailable.
pub fn discovery_source(files: Option<Vec<File>>) -> Source {
    let read = match files {
        None => Read::Unavailable,
        Some(f) if f.is_empty() => Read::Removed,
        Some(f) => Read::Value(
            serde_json::to_value(f).expect("serializing a plain derived type to JSON cannot fail"),
        ),
    };
    let decode = |v: &Value| serde_json::from_value::<Vec<File>>(v.clone()).ok();
    Source {
        key: "core/instructions".into(),
        read,
        initial: Box::new(move |v| decode(v).map(|f| render_files(&f))),
        changed: Box::new(move |p, c| {
            let after = decode(c)?;
            let Some(before) = decode(p) else {
                return Some(render_files(&after));
            };
            let (added, removed, changed) = diff_by_key(
                &before,
                &after,
                |f| f.path.clone(),
                |a, b| a.content != b.content,
            );
            let mut parts: Vec<String> = removed
                .iter()
                .map(|f| format!("The instructions from {} no longer apply.", f.path))
                .collect();
            parts.extend(added.iter().map(|f| {
                format!(
                    "New instructions apply from:\n{}",
                    render_files(&[(*f).clone()])
                )
            }));
            parts.extend(changed.iter().map(|(b, a)| {
                let diff = [
                    "The instructions from ".to_string() + &a.path + " changed. Here's the diff:",
                    "```diff".into(),
                    unified_hunks(&b.content, &a.content),
                    "```".into(),
                ]
                .join("\n");
                let replacement = format!(
                    "The instructions changed:\n{}",
                    render_files(&[(*a).clone()])
                );
                if diff.encode_utf16().count() < replacement.encode_utf16().count() {
                    diff
                } else {
                    replacement
                }
            }));
            // An update that renders nothing is no update (2.2.7).
            (!parts.is_empty()).then(|| parts.join("\n\n"))
        }),
        removed: Box::new(|_| Some("Previously loaded instructions no longer apply.".into())),
    }
}
