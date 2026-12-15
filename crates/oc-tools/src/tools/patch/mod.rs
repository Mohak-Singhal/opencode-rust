//! `patch` (`core/src/tool/plugin/patch.ts`).

use std::collections::HashMap;

use indexmap::IndexMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::file_access::{self, Kind, Target};
use crate::file_diff::{FileDiff, file_diff};
use crate::file_mutation;
use crate::formatter::Formatter;
use crate::patch::{self as grammar, Hunk};
use crate::tool::{
    DefinitionContext, Tool, ToolContext, ToolDefinition, ToolError, ToolOptions, ToolResult,
    decode, meta,
};
use crate::util::{bom, js};

mod prepare;

#[cfg(test)]
mod tests;

use prepare::{
    PatchUpdates, authorize_patch, fail, finish_update, prepare_add, prepare_delete,
    read_update_source,
};

pub const DESCRIPTION: &str = include_str!("../../../../../assets/tool/patch.txt");
/// The Lark grammar of a patch (`tool/patch-grammar.txt`), sent to models that take `patch` as a freeform tool.
pub const GRAMMAR: &str = include_str!("../../../../../assets/tool/patch-grammar.txt");

/// `usesPatch(model)` (`tool/model-policy.ts`, 2.4.1 #64515): GPT-5+ edits with `patch`, every other model with `edit`
/// and `write`. Both the model's ID and its API model ID count, lowercased: `gpt-` in either, and `oss` or `gpt-4` in
/// neither.
pub fn uses_patch(id: &str, model_id: &str) -> bool {
    let id = id.to_lowercase();
    let model_id = model_id.to_lowercase();
    (id.contains("gpt-") || model_id.contains("gpt-"))
        && !id.contains("oss")
        && !model_id.contains("oss")
        && !id.contains("gpt-4")
        && !model_id.contains("gpt-4")
}

/// The request's model uses `patch` rather than `edit`/`write` ([`uses_patch`]).
pub fn use_patch(ctx: &DefinitionContext) -> bool {
    match &ctx.model_id {
        Some(id) => uses_patch(id, ctx.api_model_id.as_deref().unwrap_or(id)),
        None => false,
    }
}

/// True when the request context has a model (hooks only run for real requests).
fn hooked(ctx: &DefinitionContext) -> bool {
    ctx.model_id.is_some()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    patch_text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Add,
    Delete,
    Update,
}

struct Prepared {
    op: Op,
    target: Target,
    content: String,
    before: String,
    after: String,
    move_target: Option<Target>,
}

struct Applied {
    resource: String,
    target: PathBuf,
}

pub struct PatchTool {
    formatter: Arc<Formatter>,
}

impl PatchTool {
    pub fn new(formatter: Arc<Formatter>) -> Self {
        Self { formatter }
    }
}

/// Remove the common leading indentation of diff body lines.
pub fn trim_diff(diff: &str) -> String {
    let lines: Vec<&str> = diff.split('\n').collect();
    let is_body = |line: &str| {
        (line.starts_with('+') || line.starts_with('-') || line.starts_with(' '))
            && !line.starts_with("---")
            && !line.starts_with("+++")
    };
    let content: Vec<&str> = lines.iter().copied().filter(|l| is_body(l)).collect();
    if content.is_empty() {
        return diff.to_string();
    }
    let mut indent = usize::MAX;
    for line in &content {
        let value = &line[1..];
        if js::trim(value).is_empty() {
            continue;
        }
        let leading = value
            .chars()
            .take_while(|c| js::is_space(*c))
            .map(char::len_utf16)
            .sum::<usize>();
        indent = indent.min(leading);
    }
    if indent == usize::MAX || indent == 0 {
        return diff.to_string();
    }
    lines
        .iter()
        .map(|line| {
            if is_body(line) {
                let rest = &line[1..];
                let skip = js::utf16_prefix_end(rest, indent);
                format!("{}{}", &line[..1], &rest[skip..])
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn patch_file(change: &Prepared, after: Option<&str>) -> FileDiff {
    let resource = change
        .move_target
        .as_ref()
        .map(|t| t.resource.clone())
        .unwrap_or_else(|| change.target.resource.clone());
    let status = match change.op {
        Op::Add => "added",
        Op::Delete => "deleted",
        Op::Update => "modified",
    };
    let diff = file_diff(
        &change.target.absolute.to_string_lossy(),
        &change.before,
        after.unwrap_or(&change.after),
        status,
    );
    FileDiff {
        file: resource,
        patch: trim_diff(&diff.patch),
        ..diff
    }
}

fn verification(message: impl Into<String>) -> ToolError {
    ToolError::new(format!("patch verification failed: {}", message.into()))
}

impl PatchTool {
    async fn resolve_target(&self, ctx: &ToolContext, value: &str) -> Result<Target, ToolError> {
        let target = file_access::resolve(ctx, value, Some(Kind::File));
        if let Some(external) = &target.external_directory {
            let metadata = meta(vec![
                ("filepath", json!(target.absolute.to_string_lossy())),
                ("parentDir", json!(external.directory.to_string_lossy())),
            ]);
            file_access::authorize_external(ctx, &[&target], Some(metadata))
                .await
                .map_err(super::perm(format!("Unable to prepare patch at {value}")))?;
        }
        Ok(target)
    }

    async fn run(
        &self,
        hunks: Vec<Hunk>,
        ctx: &ToolContext,
        applied: &mut Vec<Applied>,
    ) -> Result<Vec<FileDiff>, ToolError> {
        let (prepared, updates) = self.prepare_hunks(&hunks, ctx).await?;
        authorize_patch(ctx, &prepared).await?;
        apply_changes(&prepared, applied)?;
        let formatted = self.format_updated(&updates, ctx, applied).await?;
        let changed: Vec<PathBuf> = applied.iter().map(|a| a.target.clone()).collect();
        ctx.host.files_changed(&ctx.session_id, &changed).await;
        Ok(prepared
            .iter()
            .map(|change| {
                if change.op == Op::Delete {
                    return patch_file(change, None);
                }
                let target = change.move_target.as_ref().unwrap_or(&change.target);
                patch_file(change, formatted.get(&target.absolute).map(String::as_str))
            })
            .collect())
    }

    /// Resolves every hunk against the files as earlier hunks leave them.
    async fn prepare_hunks(
        &self,
        hunks: &[Hunk],
        ctx: &ToolContext,
    ) -> Result<(Vec<Prepared>, PatchUpdates), ToolError> {
        let mut prepared: Vec<Prepared> = Vec::new();
        // Each path's content after the hunks so far (`None`: deleted), in first-touched order
        // (a JS `Map`), so later hunks chain onto files an earlier hunk added, moved or deleted.
        let mut updates: PatchUpdates = IndexMap::new();
        for hunk in hunks {
            let target = self.resolve_target(ctx, hunk.path()).await?;
            match hunk {
                Hunk::Add { contents, .. } => {
                    prepared.push(prepare_add(contents, target, &mut updates));
                }
                Hunk::Delete { .. } => {
                    prepared.push(prepare_delete(target, &mut updates)?);
                }
                Hunk::Update {
                    path,
                    move_path,
                    chunks,
                } => {
                    let original = read_update_source(&target, &updates)?;
                    let before = bom::split(&original).text;
                    let update = grammar::derive(path, chunks, &original).map_err(verification)?;
                    let moved = match move_path {
                        Some(dest) => Some(self.resolve_target(ctx, dest).await?),
                        None => None,
                    };
                    prepared.push(finish_update(target, moved, before, update, &mut updates));
                }
            }
        }
        Ok((prepared, updates))
    }

    /// Re-reads each written file after formatting, returning its final text.
    async fn format_updated(
        &self,
        updates: &PatchUpdates,
        ctx: &ToolContext,
        applied: &[Applied],
    ) -> Result<HashMap<PathBuf, String>, ToolError> {
        let mut formatted: HashMap<PathBuf, String> = HashMap::new();
        let distinct: Vec<PathBuf> = updates
            .iter()
            .filter(|(_, value)| value.is_some())
            .map(|(target, _)| target.clone())
            .collect();
        for target in distinct {
            let display = target.to_string_lossy().into_owned();
            let current = file_mutation::read_text(&target)
                .map_err(|e| fail(format!("Failed to read {display}"), e, applied))?;
            let text = if super::format_file(&self.formatter, ctx, &target).await {
                file_mutation::sync_text_bom(&target, current.bom)
                    .map_err(|e| fail(format!("Failed to sync {display}"), e, applied))?
            } else {
                current.text
            };
            formatted.insert(target, text);
        }
        Ok(formatted)
    }
}

/// Each path's content after the hunks so far (`None`: deleted).
fn apply_changes(prepared: &[Prepared], applied: &mut Vec<Applied>) -> Result<(), ToolError> {
    for change in prepared {
        match (change.op, &change.move_target) {
            (Op::Delete, _) => {
                file_mutation::remove(&change.target.absolute).map_err(|e| {
                    fail(
                        format!("Failed to delete {}", change.target.resource),
                        e,
                        applied,
                    )
                })?;
                applied.push(Applied {
                    resource: change.target.resource.clone(),
                    target: change.target.absolute.clone(),
                });
            }
            (Op::Update, Some(dest)) => apply_move(change, dest, applied)?,
            _ => {
                file_mutation::write_bytes(&change.target.absolute, change.content.as_bytes())
                    .map_err(|e| {
                        fail(
                            format!("Failed to write {}", change.target.resource),
                            e,
                            applied,
                        )
                    })?;
                applied.push(Applied {
                    resource: change.target.resource.clone(),
                    target: change.target.absolute.clone(),
                });
            }
        }
    }
    Ok(())
}

fn apply_move(
    change: &Prepared,
    dest: &Target,
    applied: &mut Vec<Applied>,
) -> Result<(), ToolError> {
    // On macOS and Windows a move that only changes case targets the same file, so the new name
    // already exists, and writing it then removing the old one would delete the file. Such a move
    // writes in place and renames. Symlinks keep the write-and-remove path, which leaves their target
    // alone (#63655).
    let recased = dest.absolute.to_string_lossy().to_lowercase()
        == change.target.absolute.to_string_lossy().to_lowercase()
        && std::fs::symlink_metadata(&change.target.absolute).is_ok_and(|m| m.is_file())
        && std::fs::symlink_metadata(&dest.absolute).is_ok();
    let written = if recased {
        &change.target.absolute
    } else {
        &dest.absolute
    };
    file_mutation::write_bytes(written, change.content.as_bytes())
        .map_err(|e| fail(format!("Failed to write {}", dest.resource), e, applied))?;
    if recased {
        file_mutation::rename(&change.target.absolute, &dest.absolute).map_err(|e| {
            fail(
                format!("Failed to rename {}", change.target.resource),
                e,
                applied,
            )
        })?;
    } else {
        file_mutation::remove(&change.target.absolute).map_err(|e| {
            fail(
                format!(
                    "Wrote {} but failed to remove {}",
                    dest.resource, change.target.resource
                ),
                e,
                applied,
            )
        })?;
    }
    applied.push(Applied {
        resource: dest.resource.clone(),
        target: dest.absolute.clone(),
    });
    Ok(())
}

#[async_trait]
impl Tool for PatchTool {
    fn name(&self) -> &str {
        "patch"
    }

    fn options(&self) -> ToolOptions {
        ToolOptions {
            permission: Some("edit".into()),
            ..ToolOptions::direct()
        }
    }

    fn definition(&self, _ctx: &DefinitionContext) -> ToolDefinition {
        super::definition(
            "patch",
            DESCRIPTION,
            include_str!("../../../schemas/patch.json"),
        )
        .with_freeform(Some(oc_schema::Freeform::Lark {
            grammar: GRAMMAR.into(),
            field: None,
        }))
    }

    fn advertised(&self, ctx: &DefinitionContext) -> bool {
        !hooked(ctx) || use_patch(ctx)
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let input: Input = decode(input)?;
        let parsed = grammar::parse(&input.patch_text);
        let mut locks: Vec<PathBuf> = Vec::new();
        if let Ok(hunks) = &parsed {
            for hunk in hunks {
                locks.push(file_access::resolve_path(
                    &ctx.directory,
                    hunk.path(),
                    &ctx.global.home,
                ));
                if let Hunk::Update {
                    move_path: Some(dest),
                    ..
                } = hunk
                {
                    locks.push(file_access::resolve_path(
                        &ctx.directory,
                        dest,
                        &ctx.global.home,
                    ));
                }
            }
        }
        let _guard = file_mutation::with_lock(&locks).await;
        if input.patch_text.is_empty() {
            return Err(ToolError::new("patchText is required"));
        }
        let hunks =
            parsed.map_err(|e| ToolError::new(format!("patch verification failed: {e}")))?;
        if hunks.is_empty() {
            return Err(ToolError::new("patch rejected: empty patch"));
        }
        let mut applied: Vec<Applied> = Vec::new();
        let files = self.run(hunks, &ctx, &mut applied).await?;
        let files_json: Vec<Value> = files.iter().map(FileDiff::to_json).collect();
        let mut lines = vec!["Success. Updated the following files:".to_string()];
        for file in &files {
            let letter = match file.status.as_str() {
                "added" => "A",
                "deleted" => "D",
                _ => "M",
            };
            lines.push(format!("{letter} {}", file.file));
        }
        Ok(ToolResult {
            // The multi-file patch contract intentionally leaves structured output empty (#63618).
            output: Some(json!({})),
            content: vec![oc_schema::ToolContent::Text {
                text: lines.join("\n"),
            }],
            metadata: Some(meta(vec![("files", Value::Array(files_json))])),
        })
    }
}
