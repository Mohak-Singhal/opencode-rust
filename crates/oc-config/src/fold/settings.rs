//! Compaction, media, worktree, watcher and formatter settings.

use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use serde::Serialize;

use crate::schema::{Entry, FormatterEntry};

use super::documents;

/// Compaction settings overlaid field-wise (defaults: auto true, background true, keep 15000, buffer unset).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CompactionSettings {
    pub auto: Option<bool>,
    pub background: Option<bool>,
    pub buffer: Option<crate::schema::CompactionBuffer>,
    pub keep: Option<u64>,
}

pub fn compaction(entries: &[Entry]) -> CompactionSettings {
    let mut out = CompactionSettings::default();
    for (_, info) in documents(entries) {
        let Some(c) = &info.compaction else { continue };
        if c.auto.is_some() {
            out.auto = c.auto;
        }
        if c.background.is_some() {
            out.background = c.background;
        }
        if c.buffer.is_some() {
            out.buffer = c.buffer.clone();
        }
        if let Some(t) = c.keep.as_ref().and_then(|k| k.tokens) {
            out.keep = Some(t);
        }
    }
    out
}

/// Image settings overlaid field-wise (defaults `true`, `2000`, `2000`, `5242880`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImageSettings {
    pub auto_resize: bool,
    pub max_width: u64,
    pub max_height: u64,
    pub max_base64_bytes: u64,
}

impl Default for ImageSettings {
    fn default() -> Self {
        ImageSettings {
            auto_resize: true,
            max_width: 2000,
            max_height: 2000,
            max_base64_bytes: 5_242_880,
        }
    }
}

pub fn media_image(entries: &[Entry]) -> ImageSettings {
    let mut out = ImageSettings::default();
    for (_, info) in documents(entries) {
        let Some(c) = info.media.as_ref().and_then(|m| m.image.as_ref()) else {
            continue;
        };
        if let Some(v) = c.auto_resize {
            out.auto_resize = v;
        }
        if let Some(v) = c.max_width {
            out.max_width = v;
        }
        if let Some(v) = c.max_height {
            out.max_height = v;
        }
        if let Some(v) = c.max_base64_bytes {
            out.max_base64_bytes = v;
        }
    }
    out
}

/// `worktree.directory` of the last defining document, resolved: `~/` → home, else resolved
/// against the project's canonical checkout.
pub fn worktree_directory(
    entries: &[Entry],
    home: &Path,
    project_canonical: &Path,
) -> Option<PathBuf> {
    let mut out = None;
    for (_, info) in documents(entries) {
        let Some(w) = &info.worktree else { continue };
        out = Some(match w.directory.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => crate::discovery::lexical(&project_canonical.join(&w.directory)),
        });
    }
    out
}

/// `watcher.ignore`: concatenated across documents.
pub fn watcher_ignore(entries: &[Entry]) -> Vec<String> {
    documents(entries)
        .flat_map(|(_, i)| {
            i.watcher
                .iter()
                .flat_map(|w| w.ignore.iter().flatten().cloned())
        })
        .collect()
}

/// Folded formatter configuration.
#[derive(Debug, Clone, PartialEq)]
pub enum FormatterConfig {
    Enabled(bool),
    Entries(IndexMap<String, FormatterEntry>),
}

/// `formatter`: a boolean resets everything before it; an object merges per formatter name
/// (`{...prev, ...item, environment: {...prev.environment, ...item.environment}}`).
pub fn formatter(entries: &[Entry]) -> Option<FormatterConfig> {
    let mut result: Option<FormatterConfig> = None;
    for (_, info) in documents(entries) {
        match &info.formatter {
            None => {}
            Some(crate::schema::Formatter::Enabled(b)) => {
                result = Some(FormatterConfig::Enabled(*b))
            }
            Some(crate::schema::Formatter::Entries(items)) => {
                let mut merged = match result.take() {
                    Some(FormatterConfig::Entries(m)) => m,
                    _ => IndexMap::new(),
                };
                for (name, item) in items {
                    let prev = merged.get(name).cloned().unwrap_or_default();
                    let mut environment = prev.environment.clone().unwrap_or_default();
                    environment.extend(item.environment.clone().unwrap_or_default());
                    merged.insert(
                        name.clone(),
                        FormatterEntry {
                            disabled: item.disabled.or(prev.disabled),
                            command: item.command.clone().or(prev.command),
                            environment: Some(environment),
                            extensions: item.extensions.clone().or(prev.extensions),
                        },
                    );
                }
                result = Some(FormatterConfig::Entries(merged));
            }
        }
    }
    result
}
