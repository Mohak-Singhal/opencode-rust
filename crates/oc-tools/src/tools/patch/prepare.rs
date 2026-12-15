//! Patch preparation: add/delete/update source resolution and failure
//! reporting (extracted from `patch.rs`; used by the tool impl in `patch/mod.rs`).

use std::path::PathBuf;

use indexmap::IndexMap;

use super::{Applied, Op, Prepared, Target, patch_file, verification};
use serde_json::json;

use crate::file_mutation::{self, FileError};
use crate::patch::{self as grammar};
use serde_json::Value;

use crate::file_diff::FileDiff;
use crate::tool::{ToolContext, ToolError, meta};
use crate::util::bom;

pub(super) type PatchUpdates = IndexMap<PathBuf, Option<String>>;

pub(super) fn prepare_add(contents: &str, target: Target, updates: &mut PatchUpdates) -> Prepared {
    let content = if contents.ends_with('\n') || contents.is_empty() {
        contents.to_string()
    } else {
        format!("{contents}\n")
    };
    let after = bom::split(&content).text;
    updates.insert(target.absolute.clone(), Some(content.clone()));
    Prepared {
        op: Op::Add,
        target,
        content,
        before: String::new(),
        after,
        move_target: None,
    }
}

pub(super) fn prepare_delete(
    target: Target,
    updates: &mut PatchUpdates,
) -> Result<Prepared, ToolError> {
    let before = match updates.get(&target.absolute) {
        Some(None) => {
            return Err(verification(format!(
                "Failed to delete {}: file does not exist",
                target.resource
            )));
        }
        Some(Some(previous)) => bom::split(previous).text,
        None => {
            file_mutation::read_text(&target.absolute)
                .map_err(|e| {
                    verification(format!(
                        "Failed to delete {}: {}",
                        target.resource,
                        e.patch_message()
                    ))
                })?
                .text
        }
    };
    updates.insert(target.absolute.clone(), None);
    Ok(Prepared {
        op: Op::Delete,
        target,
        content: String::new(),
        before,
        after: String::new(),
        move_target: None,
    })
}

/// The file's current content for an update hunk: an earlier hunk's result, or the file on disk.
pub(super) fn read_update_source(
    target: &Target,
    updates: &PatchUpdates,
) -> Result<String, ToolError> {
    match updates.get(&target.absolute) {
        Some(None) => Err(verification(format!(
            "Failed to read file to update {}: file does not exist",
            target.absolute.to_string_lossy()
        ))),
        Some(Some(previous)) => Ok(previous.clone()),
        None => {
            let text = file_mutation::read_editable_text(&target.absolute).map_err(|e| {
                verification(format!(
                    "Failed to read file to update {}: {}",
                    target.absolute.to_string_lossy(),
                    e.patch_message()
                ))
            })?;
            Ok(bom::join(&text.text, text.bom))
        }
    }
}

pub(super) fn finish_update(
    target: Target,
    moved: Option<Target>,
    before: String,
    update: grammar::FileUpdate,
    updates: &mut PatchUpdates,
) -> Prepared {
    // A move onto the file itself is a plain update.
    let move_target = moved.filter(|dest| dest.absolute != target.absolute);
    let content = grammar::join_bom(&update.content, update.bom);
    match &move_target {
        Some(dest) => {
            updates.insert(target.absolute.clone(), None);
            updates.insert(dest.absolute.clone(), Some(content.clone()));
        }
        None => {
            updates.insert(target.absolute.clone(), Some(content.clone()));
        }
    }
    Prepared {
        op: Op::Update,
        target,
        content,
        before,
        after: update.content,
        move_target,
    }
}

/// Asks for `edit` permission over every touched resource, showing the combined diff.
pub(super) async fn authorize_patch(
    ctx: &ToolContext,
    prepared: &[Prepared],
) -> Result<(), ToolError> {
    let patch_files: Vec<FileDiff> = prepared.iter().map(|c| patch_file(c, None)).collect();
    let targets: Vec<&Target> = prepared
        .iter()
        .flat_map(|c| std::iter::once(&c.target).chain(c.move_target.iter()))
        .collect();
    let mut resources: Vec<String> = Vec::new();
    for t in &targets {
        if !resources.contains(&t.resource) {
            resources.push(t.resource.clone());
        }
    }
    let metadata = meta(vec![
        (
            "filepath",
            json!(
                targets
                    .iter()
                    .map(|t| t.resource.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ),
        (
            "diff",
            json!(
                patch_files
                    .iter()
                    .map(|f| format!("{}\n", f.patch))
                    .collect::<String>()
            ),
        ),
        (
            "files",
            Value::Array(patch_files.iter().map(FileDiff::to_json).collect()),
        ),
    ]);
    crate::tools::assert(
        ctx,
        "edit",
        resources,
        Some(vec!["*".into()]),
        Some(metadata),
    )
    .await
    .map_err(crate::tools::perm("Unable to apply patch"))
}

/// A failed file operation, naming what was already applied.
pub(super) fn fail(operation: String, error: FileError, applied: &[Applied]) -> ToolError {
    let completed = applied
        .iter()
        .map(|a| a.resource.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    ToolError::new(format!(
        "{operation}: {}{}",
        error.patch_message(),
        if completed.is_empty() {
            String::new()
        } else {
            format!(". Completed before failure: {completed}")
        }
    ))
}
