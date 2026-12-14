//! Structured tool snapshots.

use super::inline::{display_path, input_str, list, patch_title};
use super::{DiffItem, ToolFrame, ToolSnapshot};
use crate::mini::util::text;
use crate::util::locale;
use crate::util::todo::parse_todos;
use serde_json::Value;

pub(super) fn snap(name: &str, p: &ToolFrame) -> Option<ToolSnapshot> {
    match name {
        "write" => {
            let file = input_str(p, "path").unwrap_or_default();
            let content = input_str(p, "content").unwrap_or_default();
            if file.is_empty() && content.is_empty() {
                return None;
            }
            Some(ToolSnapshot::Code {
                title: format!("# Wrote {}", display_path(p, Some(&file), false)),
                content,
                file: Some(file),
            })
        }
        "edit" => {
            let item = list(p.meta.get("files")).into_iter().next();
            let file = item
                .as_ref()
                .map(|i| text(i.get("file")))
                .filter(|s| !s.is_empty())
                .or_else(|| input_str(p, "path").filter(|s| !s.is_empty()))
                .unwrap_or_default();
            let diff = item
                .as_ref()
                .map(|i| text(i.get("patch")))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| text(p.meta.get("diff")));
            if file.is_empty() || diff.trim().is_empty() {
                return None;
            }
            Some(ToolSnapshot::Diff {
                items: vec![DiffItem {
                    title: format!("# Edited {}", display_path(p, Some(&file), false)),
                    diff,
                    file: Some(file),
                    deletions: None,
                }],
            })
        }
        "patch" => {
            let files = list(p.meta.get("files"));
            if files.is_empty() {
                return None;
            }
            let items: Vec<DiffItem> = files
                .iter()
                .filter(|f| f.is_object())
                .filter_map(|f| {
                    let diff = f
                        .get("patch")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    if diff.trim().is_empty() {
                        return None;
                    }
                    Some(DiffItem {
                        title: patch_title(f, p.directory.as_deref()),
                        diff,
                        file: f
                            .get("file")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string()),
                        deletions: Some(
                            f.get("deletions")
                                .and_then(|v| v.as_f64())
                                .map(|d| d as i64)
                                .unwrap_or(0),
                        ),
                    })
                })
                .collect();
            if items.len() != files.len() {
                return None;
            }
            Some(ToolSnapshot::Diff { items })
        }
        "subagent" => {
            let kind = locale::titlecase(
                &input_str(p, "agent")
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "general".into()),
            );
            let rows = input_str(p, "description")
                .filter(|s| !s.is_empty())
                .into_iter()
                .collect();
            Some(ToolSnapshot::Task {
                title: format!("# {kind} Subagent"),
                rows,
                tail: String::new(),
            })
        }
        "todowrite" => Some(ToolSnapshot::Todo {
            items: parse_todos(p.input.get("todos").unwrap_or(&Value::Null)),
        }),
        "question" => {
            let answers = list(p.meta.get("answers"));
            let items = list(p.input.get("questions"))
                .iter()
                .enumerate()
                .map(|(i, item)| {
                    let answer: Vec<String> = list(answers.get(i))
                        .iter()
                        .filter_map(|a| a.as_str().map(|s| s.to_string()))
                        .collect();
                    let question = item
                        .get("question")
                        .and_then(|q| q.as_str())
                        .filter(|q| !q.is_empty())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| format!("Question {}", i + 1));
                    (
                        question,
                        if answer.is_empty() {
                            "(no answer)".to_string()
                        } else {
                            answer.join(", ")
                        },
                    )
                })
                .collect();
            Some(ToolSnapshot::Question {
                items,
                tail: String::new(),
            })
        }
        _ => None,
    }
}
