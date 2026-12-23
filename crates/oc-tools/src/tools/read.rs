//! `read` (`core/src/tool/plugin/read.ts`, `core/src/tool/read-filesystem.ts`).

use async_trait::async_trait;
use base64::Engine;
use oc_schema::ToolContent;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::file_access::{self, Target};
use crate::tool::{
    DefinitionContext, ErrorCause, Tool, ToolContext, ToolDefinition, ToolError, ToolOptions,
    ToolResult, decode, meta,
};
use crate::util;

#[cfg(test)]
mod audio_video_tests;
mod filesystem;
mod instructions;
mod missing;
mod skill_uri;
#[cfg(test)]
mod tests;

pub use filesystem::{VirtualFiles, list_dir, read};
pub use instructions::{instruction_filenames, prefer_agents};

use instructions::discover_agents;
use missing::{alternate_path, map_read_error, missing};
use skill_uri::parse_skill_uri;

pub const MAX_READ_LINES: usize = 2_000;
pub const MAX_READ_BYTES: usize = 50 * 1024;
pub const MAX_MEDIA_INGEST_BYTES: u64 = 20 * 1024 * 1024;
const FIRST_CHUNK: usize = 256 * 1024;
/// The largest chunk read while skipping lines before the page (2.4.1, #65611).
const MAX_SCAN_CHUNK: usize = 4 * 1024 * 1024;
/// Lines an offset past the end returns from the file's end.
const TAIL_LINES: usize = 100;
const MAX_LINE_LENGTH: usize = 2_000;
const MAX_LINE_SUFFIX: &str = "... (line truncated to 2000 chars)";
pub const MEDIA_MIMES: [&str; 5] = [
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "application/pdf",
];

pub const DESCRIPTION: &str = "Read the contents of a file or directory. Supports text files, images, and PDFs. Each text line is prefixed by its 1-based line number as <line>: <content>. The prefix is for reference and is not part of the file content. Directory entries are returned one per line. Use offset and limit to read large files or directories in sections. Prefer one larger read over many small slices, and use grep to find specific content in large files.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListType {
    File,
    Directory,
    Symlink,
}

/// Structured read output (`ReadToolFileSystem.Output`, 2.3.1): text with its first line number and line count, a
/// directory page, or media whose bytes travel beside the reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadOutput {
    /// Whole-file content keeps its final newline; a page's selected trailing blank line is an empty last line, so
    /// `line_count` decides which pieces are lines.
    Text {
        content: String,
        offset: usize,
        line_count: usize,
        next: Option<usize>,
    },
    Directory {
        entries: Vec<String>,
        next: Option<usize>,
    },
    Media {
        uri: String,
        mime: String,
        name: String,
        bytes: Vec<u8>,
    },
}

impl ReadOutput {
    /// The tool's structured output; media leaves its bytes out. Small fields come before the large content
    /// (2.4.1).
    pub fn to_json(&self) -> Value {
        match self {
            ReadOutput::Text {
                content,
                offset,
                line_count,
                next,
            } => {
                let mut v = json!({"type": "text", "offset": offset, "lineCount": line_count});
                if let Some(next) = next {
                    v["next"] = json!(next);
                }
                v["content"] = json!(content);
                v
            }
            ReadOutput::Directory { entries, next } => {
                let mut v = json!({"type": "directory"});
                if let Some(next) = next {
                    v["next"] = json!(next);
                }
                v["entries"] = json!(entries);
                v
            }
            ReadOutput::Media {
                uri, mime, name, ..
            } => json!({"type": "media", "mime": mime, "name": name, "uri": uri}),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    NotFound,
    Failed(String),
    Binary {
        resource: String,
    },
    MediaLimit {
        resource: String,
    },
    PathKind {
        resource: String,
        expected: &'static str,
    },
    DirectoryOffset {
        resource: String,
    },
}

impl ReadError {
    pub fn message(&self) -> String {
        match self {
            ReadError::NotFound => "File not found".into(),
            ReadError::Failed(m) => m.clone(),
            ReadError::Binary { resource } => format!("Cannot read binary file: {resource}"),
            ReadError::MediaLimit { resource } => {
                format!("Media exceeds {MAX_MEDIA_INGEST_BYTES} byte ingestion limit: {resource}")
            }
            ReadError::PathKind { resource, expected } => {
                format!("Path is not {expected}: {resource}")
            }
            ReadError::DirectoryOffset { resource } => {
                format!("A negative offset only works for files, and {resource} is a directory")
            }
        }
    }
}

/// `PageInput`: a negative `offset` counts back from the file's last line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Page {
    pub offset: Option<i64>,
    pub limit: Option<usize>,
}

impl Page {
    /// `page.offset || 1`.
    fn start(&self) -> i64 {
        self.offset.filter(|o| *o != 0).unwrap_or(1)
    }

    /// `Math.min(page.limit || MAX_READ_LINES, MAX_READ_LINES)`.
    fn lines(&self) -> usize {
        self.limit
            .filter(|l| *l != 0)
            .unwrap_or(MAX_READ_LINES)
            .min(MAX_READ_LINES)
    }

    /// `Math.min(page.limit || TAIL_LINES, TAIL_LINES)`.
    fn tail(&self) -> usize {
        self.limit
            .filter(|l| *l != 0)
            .unwrap_or(TAIL_LINES)
            .min(TAIL_LINES)
    }
}

/// `mediaKind` (`tool/plugin/read.ts`, v2.4.6 #68388): the label of a media read.
fn media_kind(mime: &str) -> &'static str {
    if mime == "application/pdf" {
        "PDF"
    } else if mime.starts_with("audio/") {
        "Audio"
    } else if mime.starts_with("video/") {
        "Video"
    } else {
        "Image"
    }
}

/// `toModelContent(path, offset, output)`.
pub fn to_model_content(path: &str, offset: Option<i64>, output: &ReadOutput) -> Vec<ToolContent> {
    let continuation = |next: &Option<usize>| {
        next.map(|next| format!("[Output truncated. Continue reading with offset: {next}]"))
    };
    match output {
        ReadOutput::Media { mime, bytes, .. } => vec![
            ToolContent::Text {
                text: format!("{} read successfully: {path} [{mime}]", media_kind(mime)),
            },
            ToolContent::File {
                uri: format!(
                    "data:{mime};base64,{}",
                    base64::engine::general_purpose::STANDARD.encode(bytes)
                ),
                mime: mime.clone(),
                name: Some(path.to_string()),
            },
        ],
        ReadOutput::Directory { entries, next } => {
            let start = offset.filter(|o| *o != 0).unwrap_or(1);
            let mut lines = vec![if entries.is_empty() {
                format!("Read directory {path}, 0 entries")
            } else {
                format!(
                    "Read directory {path}, entries {start}-{}",
                    start + entries.len() as i64 - 1
                )
            }];
            lines.extend(entries.iter().cloned());
            lines.extend(continuation(next));
            vec![ToolContent::Text {
                text: lines.join("\n"),
            }]
        }
        ReadOutput::Text {
            content,
            offset: start,
            line_count,
            next,
        } => {
            let start = *start;
            let items: Vec<&str> = if *line_count == 0 {
                Vec::new()
            } else {
                content.split('\n').take(*line_count).collect()
            };
            // A page that starts before the requested offset is the file's tail, returned for an offset past the end.
            let total = (start + items.len()) as i64 - 1;
            let past_end = offset.is_some_and(|o| (start as i64) < o);
            let mut header = if items.is_empty() {
                format!("Read file {path}, 0 lines")
            } else {
                format!("Read file {path}, lines {start}-{total}")
            };
            if let Some(offset) = offset.filter(|_| past_end) {
                let unit = if total == 1 { "line" } else { "lines" };
                header.push_str(&format!(
                    " (offset {offset} is past the end; the file has {total} {unit})"
                ));
            }
            let mut lines = vec![header];
            lines.extend(
                items
                    .iter()
                    .enumerate()
                    .map(|(i, l)| format!("{}: {l}", start + i)),
            );
            lines.extend(continuation(next));
            vec![ToolContent::Text {
                text: lines.join("\n"),
            }]
        }
    }
}

#[derive(Deserialize)]
struct Input {
    path: String,
    offset: Option<i64>,
    limit: Option<usize>,
}

pub struct ReadTool;

fn result(shown: &str, offset: Option<i64>, output: ReadOutput) -> Result<ToolResult, ToolError> {
    let truncated = match &output {
        ReadOutput::Media { .. } => false,
        ReadOutput::Text { next, .. } | ReadOutput::Directory { next, .. } => next.is_some(),
    };
    Ok(ToolResult {
        content: to_model_content(shown, offset, &output),
        output: Some(output.to_json()),
        metadata: Some(meta(vec![("truncated", Value::Bool(truncated))])),
    })
}

impl ReadTool {
    /// A `skill://` URI reads the skill's in-memory files after the `skill` and `read` approvals; nothing is
    /// discovered around it.
    async fn read_skill(
        &self,
        input: &Input,
        ctx: &ToolContext,
        page: Page,
    ) -> Result<ToolResult, ToolError> {
        let leaf = format!("Unable to read {}", input.path);
        let not_found = || ToolError::new(format!("File not found: {}", input.path));
        let Some(parsed) = parse_skill_uri(&input.path) else {
            return Err(not_found());
        };
        let skill = match ctx.host.get_skill(&parsed.id).await {
            Ok(Some(skill)) if skill.path.to_string_lossy().starts_with("skill://") => skill,
            Ok(_) => return Err(not_found()),
            Err(message) => return Err(ToolError::with_cause(leaf, ErrorCause::Error(message))),
        };
        super::assert(
            ctx,
            "skill",
            vec![skill.id.clone()],
            Some(vec![skill.id.clone()]),
            None,
        )
        .await
        .map_err(super::perm(leaf.clone()))?;
        super::assert(
            ctx,
            "read",
            vec![parsed.uri.clone()],
            Some(vec!["*".into()]),
            None,
        )
        .await
        .map_err(super::perm(leaf.clone()))?;
        let requested = parsed.target.trim_start_matches('/');
        let virtual_files = match ctx.host.read_skill_file(&skill.id, requested).await {
            Ok(Some(bytes)) => {
                VirtualFiles::with_file(&skill.content, &skill.files, requested, bytes)
            }
            Ok(None) => VirtualFiles::new(&skill.content, &skill.files),
            Err(message) => return Err(ToolError::with_cause(leaf, ErrorCause::Error(message))),
        };
        let output = match virtual_files.read(&parsed.target, &input.path, page) {
            Ok(output) => output,
            Err(ReadError::NotFound) => return Err(not_found()),
            Err(error) => return Err(map_read_error(error, &input.path)),
        };
        result(&input.path, input.offset, output)
    }
}

#[async_trait]
impl Tool for ReadTool {
    fn name(&self) -> &str {
        "read"
    }

    fn options(&self) -> ToolOptions {
        ToolOptions::direct()
    }

    fn definition(&self, _ctx: &DefinitionContext) -> ToolDefinition {
        super::definition("read", DESCRIPTION, include_str!("../../schemas/read.json"))
    }

    fn validate(&self, input: &Value) -> Vec<crate::validate::Issue> {
        // The upstream tool reports its specific zero-limit error from `execute`, even though its advertised schema
        // requires a positive integer. Let exactly zero reach that check; keep all other schema validation intact.
        let mut validation_input = input.clone();
        if input
            .get("limit")
            .and_then(Value::as_f64)
            .is_some_and(|limit| limit == 0.0)
        {
            validation_input["limit"] = json!(1);
        }
        crate::validate::validate(
            &self.definition(&DefinitionContext::default()).input_schema,
            &validation_input,
            crate::validate::Flavor::Effect,
        )
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let input: Input = decode(input)?;
        if input.limit == Some(0) {
            return Err(ToolError::new("Limit must be a positive integer"));
        }
        let page = Page {
            offset: input.offset,
            limit: input.limit,
        };
        if input.path.starts_with("skill://") {
            return self.read_skill(&input, &ctx, page).await;
        }
        let leaf = format!("Unable to read {}", input.path);
        let requested = file_access::authorize_read(&ctx, &input.path, None)
            .await
            .map_err(super::perm(leaf.clone()))?;
        let (output, target, shown): (ReadOutput, Target, String) =
            match read(&requested.absolute, &requested.resource, page) {
                Ok(output) => (output, requested.clone(), input.path.clone()),
                Err(ReadError::NotFound) => {
                    let Some(alternate) = alternate_path(&requested.absolute) else {
                        return Err(missing(&ctx, &input.path, &requested).await);
                    };
                    let target = file_access::authorize_read(
                        &ctx,
                        &alternate.to_string_lossy(),
                        Some(&requested),
                    )
                    .await
                    .map_err(super::perm(leaf.clone()))?;
                    match read(&target.absolute, &target.resource, page) {
                        Ok(ReadOutput::Directory { .. }) | Err(ReadError::NotFound) => {
                            return Err(missing(&ctx, &input.path, &requested).await);
                        }
                        Ok(output) => {
                            let shown = util::join_str(
                                &util::dirname_str(&input.path),
                                &util::basename(&alternate.to_string_lossy()),
                            );
                            (output, target, shown)
                        }
                        Err(error) => return Err(map_read_error(error, &input.path)),
                    }
                }
                Err(error) => return Err(map_read_error(error, &input.path)),
            };
        if target.external_directory.is_none() {
            let candidates = discover_agents(
                &target.absolute,
                &ctx.directory,
                matches!(output, ReadOutput::Directory { .. }),
                ctx.config.instructions_claude,
            );
            if !candidates.is_empty() {
                let _ = ctx
                    .host
                    .load_instructions(&ctx.session_id, candidates)
                    .await;
            }
        }
        result(&shown, input.offset, output)
    }
}
