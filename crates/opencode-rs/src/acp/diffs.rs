//! File diffs for permission requests and completed edit/patch calls (`acp/permission.ts`:
//! `withCompletedDiffs`, `permissionPreviews`).

use oc_tools::jsdiff;
use oc_tools::patch::Hunk;
use serde_json::{Value, json};

use super::protocol::{absolutize, s};
use super::tools::{canonical, patch_hunks};

/// A `{type: "diff", path, oldText, newText}` tool-call content item.
fn diff_item(path: &str, old_text: Option<&str>, new_text: &str) -> Value {
    json!({"type": "diff", "path": path, "oldText": old_text, "newText": new_text})
}

pub(super) struct FileInfo {
    pub(super) file: String,
    pub(super) patch: String,
    pub(super) status: String,
}

/// `Schema.decodeUnknownOption(Schema.Array(FileDiff.Info))(metadata?.files)`: every entry must
/// decode, or there are none.
fn decode_files(metadata: Option<&Value>) -> Vec<FileInfo> {
    let count = |v: Option<&Value>| {
        v.and_then(Value::as_f64)
            .is_some_and(|n| n.is_finite() && n >= 0.0 && n.fract() == 0.0)
    };
    let Some(files) = metadata
        .and_then(|m| m.get("files"))
        .and_then(Value::as_array)
    else {
        return vec![];
    };
    let mut out = Vec::with_capacity(files.len());
    for f in files {
        let (Some(file), Some(patch), Some(status)) = (
            f.get("file").and_then(Value::as_str),
            f.get("patch").and_then(Value::as_str),
            f.get("status").and_then(Value::as_str),
        ) else {
            return vec![];
        };
        if !count(f.get("additions"))
            || !count(f.get("deletions"))
            || !["added", "deleted", "modified"].contains(&status)
        {
            return vec![];
        }
        out.push(FileInfo {
            file: file.into(),
            patch: patch.into(),
            status: status.into(),
        });
    }
    out
}

/// `Bun.file(path).text()`.
fn read_text(path: &str) -> Option<String> {
    std::fs::read(path)
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// `withCompletedDiffs(update, source, cwd)`: appends a diff per changed file in the completed
/// tool's `metadata.files`, rebuilding the old text by reversing the recorded patch against the
/// file as it is now.
pub(super) fn with_completed_diffs(
    mut update: Value,
    tool_name: &str,
    input: &Value,
    metadata: Option<&Value>,
    cwd: &str,
) -> Value {
    if s(&update, "sessionUpdate") != "tool_call_update" {
        return update;
    }
    // A script lists each change it made, some without a diff, and the same file more than once; rebuilding them from
    // the file on disk would show its final text for every change.
    if canonical(tool_name) == "execute" {
        return update;
    }
    let hunks = if canonical(tool_name) == "patch" {
        patch_hunks(input)
    } else {
        vec![]
    };
    let diffs: Vec<Value> = decode_files(metadata)
        .iter()
        .filter_map(|f| completed_diff(f, &hunks, cwd))
        .collect();
    if diffs.is_empty() {
        return update;
    }
    match update.get_mut("content").and_then(Value::as_array_mut) {
        Some(content) => content.extend(diffs),
        None => update["content"] = Value::Array(diffs),
    }
    update
}

fn completed_diff(file: &FileInfo, hunks: &[Hunk], cwd: &str) -> Option<Value> {
    let path = absolutize(&file.file, cwd);
    let new_text = if file.status == "deleted" {
        String::new()
    } else {
        read_text(&path)?
    };
    if file.status == "added" {
        return Some(diff_item(&path, None, &new_text));
    }
    let recorded = jsdiff::parse_patch(&file.patch).ok()?.into_iter().next()?;
    if let Some(old_text) = jsdiff::apply_patch(&new_text, &jsdiff::reverse_patch(&recorded)) {
        return Some(diff_item(&path, Some(&old_text), &new_text));
    }
    // Core trims indentation from patch-tool diffs, so rebuild those from its hunks and keep them if the ranges agree.
    let hunk = hunks.iter().find(|h| matches!(h, Hunk::Update { path: p, move_path, .. } if absolutize(move_path.as_deref().unwrap_or(p), cwd) == path));
    let Some(Hunk::Update {
        path: hunk_path,
        chunks,
        ..
    }) = hunk
    else {
        return None;
    };
    if chunks
        .iter()
        .any(|c| c.old_lines.is_empty() || c.new_lines.is_empty())
    {
        return None;
    }
    let swapped: Vec<_> = chunks
        .iter()
        .map(|c| oc_tools::patch::UpdateFileChunk {
            old_lines: c.new_lines.clone(),
            new_lines: c.old_lines.clone(),
            ..c.clone()
        })
        .collect();
    let rebuilt = oc_tools::patch::derive(hunk_path, &swapped, &new_text)
        .ok()?
        .content;
    let ranges = |h: &[jsdiff::PatchHunk]| {
        h.iter()
            .map(|h| (h.old_start, h.old_lines, h.new_start, h.new_lines))
            .collect::<Vec<_>>()
    };
    (ranges(&jsdiff::structured_patch(&rebuilt, &new_text)) == ranges(&recorded))
        .then(|| diff_item(&path, Some(&rebuilt), &new_text))
}

/// `permissionPreviews(toolName, input, metadata, cwd)`: the diffs a permission request shows.
/// Any failure drops every preview, like upstream's `orElseSucceed`.
pub(super) fn permission_previews(
    tool_name: &str,
    input: &Value,
    metadata: Option<&Value>,
    cwd: &str,
) -> Vec<Value> {
    let previews = if canonical(tool_name) == "patch" {
        patch_previews(input, cwd)
    } else {
        decode_files(metadata)
            .iter()
            .map(|f| {
                let path = absolutize(&f.file, cwd);
                let old_text = if f.status == "added" {
                    None
                } else {
                    Some(read_text(&path)?)
                };
                let new_text =
                    jsdiff::apply_patch_str(old_text.as_deref().unwrap_or(""), &f.patch).ok()?;
                Some(new_text.map(|n| diff_item(&path, old_text.as_deref(), &n)))
            })
            .collect::<Option<Vec<_>>>()
            .map(|v| v.into_iter().flatten().collect())
    };
    previews.unwrap_or_default()
}

// Core trims the patch tool's diffs for display, which breaks `applyPatch`, so its previews come from its own hunks.
fn patch_previews(input: &Value, cwd: &str) -> Option<Vec<Value>> {
    patch_hunks(input)
        .iter()
        .map(|hunk| {
            let path = absolutize(hunk.path(), cwd);
            match hunk {
                Hunk::Add { contents, .. } => {
                    let new_text = if contents.ends_with('\n') || contents.is_empty() {
                        contents.clone()
                    } else {
                        format!("{contents}\n")
                    };
                    Some(diff_item(&path, None, &new_text))
                }
                Hunk::Delete { .. } => Some(diff_item(&path, Some(&read_text(&path)?), "")),
                Hunk::Update {
                    path: rel,
                    move_path,
                    chunks,
                } => {
                    let old_text = read_text(&path)?;
                    let derived = oc_tools::patch::derive(rel, chunks, &old_text).ok()?;
                    let target = move_path
                        .as_deref()
                        .map(|m| absolutize(m, cwd))
                        .unwrap_or(path);
                    Some(diff_item(&target, Some(&old_text), &derived.content))
                }
            }
        })
        .collect()
}
