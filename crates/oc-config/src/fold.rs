//! Per-key fold helpers over the entry list (spec 01 §6.6). Entries are folded from lowest to
//! highest priority; each function reproduces the corresponding domain plugin's rule.

use std::path::PathBuf;

use crate::schema::{
    Entry, Experimental, Info, ModelSelection, Provider, ToolOutput, Warming, WebSearch,
};

mod agents;
mod mcp;
mod permissions;
mod providers;
mod references;
mod settings;

pub use self::agents::{AgentFold, AgentState, agents};
pub use self::mcp::{
    MCP_DEFAULT_CATALOG_MS, MCP_DEFAULT_EXECUTION_MS, MCP_DEFAULT_STARTUP_MS, mcp_servers,
    mcp_timeout,
};
pub use self::permissions::{PATH_ACTIONS, expand_home, expand_permissions, permissions};
pub use self::providers::{
    ResolvedCapabilities, configured_providers, merge_capabilities, merge_headers, merge_overlay,
    normalize_cost, overlay_model, providers,
};
pub use self::references::{ReferenceSource, references, valid_alias};
pub use self::settings::{
    CompactionSettings, FormatterConfig, ImageSettings, compaction, formatter, media_image,
    watcher_ignore, worktree_directory,
};

fn documents(entries: &[Entry]) -> impl Iterator<Item = (&Option<PathBuf>, &Info)> {
    entries.iter().filter_map(|e| match e {
        Entry::Document { path, info, .. } => Some((path, info.as_ref())),
        Entry::Directory { .. } => None,
    })
}

/// `Config.latest(entries, key)`: the value of the last document defining it.
pub fn latest<'a, T>(
    entries: &'a [Entry],
    get: impl Fn(&'a Info) -> Option<&'a T>,
) -> Option<&'a T> {
    entries.iter().rev().filter_map(Entry::info).find_map(get)
}

/// `shell`: latest defined; empty strings are ignored by the consumer.
pub fn shell(entries: &[Entry]) -> Option<&str> {
    latest(entries, |i| i.shell.as_ref())
        .map(String::as_str)
        .filter(|s| !s.is_empty())
}

/// `model`: latest defined (whole selection).
pub fn model(entries: &[Entry]) -> Option<&ModelSelection> {
    latest(entries, |i| i.model.as_ref())
}

/// `default_agent`: latest defined (pass JSON + Markdown agent documents).
pub fn default_agent(entries: &[Entry]) -> Option<&str> {
    latest(entries, |i| i.default_agent.as_ref()).map(String::as_str)
}

/// `snapshots`: latest defined.
pub fn snapshots(entries: &[Entry]) -> Option<bool> {
    latest(entries, |i| i.snapshots.as_ref()).copied()
}

/// Tool output defaults (`core/src/tool-output.ts`).
pub const TOOL_OUTPUT_MAX_LINES: u64 = 2000;
pub const TOOL_OUTPUT_MAX_BYTES: u64 = 51200;

/// `tool_output`: latest defined object (not field-merged).
pub fn tool_output(entries: &[Entry]) -> Option<&ToolOutput> {
    latest(entries, |i| i.tool_output.as_ref())
}

/// Web search default selection: `None` = unchanged, `Some(None)` = disabled, `Some(Some(id))`.
pub fn websearch(entries: &[Entry]) -> Option<Option<&str>> {
    latest(entries, |i| i.websearch.as_ref()).map(|w| match w {
        WebSearch::Disabled => None,
        WebSearch::Provider(p) => Some(p.as_str()),
    })
}

/// Warming defaults (`core/src/plugin/warming.ts`).
pub const WARMING_PROMPT: &str =
    "This is a keep-alive request. Do not perform any work or use tools. Reply with exactly: OK";

/// `Config.latest(entries, "warming")`: the latest defined top-level `warming`. The warming plugin
/// (`oc_core::warming`) merges it with the request model's `cache.warming` and resolves `"auto"` from its `cache.ttl`.
pub fn warming(entries: &[Entry]) -> Option<&Warming> {
    latest(entries, |i| i.warming.as_ref())
}

/// `experimental`: latest document that has `experimental` (whole object).
pub fn experimental(entries: &[Entry]) -> Option<&Experimental> {
    latest(entries, |i| i.experimental.as_ref())
}

/// `experimental.image_generate`, read per field: the latest document that sets it, so a later config that
/// sets other experimental options doesn't hide it.
pub fn image_generate(entries: &[Entry]) -> Option<&crate::schema::ImageGenerate> {
    latest(entries, |i| {
        i.experimental
            .as_ref()
            .and_then(|e| e.image_generate.as_ref())
    })
}

/// `experimental.video_generate`: latest explicitly configured value wins independently of
/// other `experimental` fields. An explicit `false` disables the video generation endpoints.
pub fn video_generate(entries: &[Entry]) -> Option<&crate::schema::VideoGenerate> {
    latest(entries, |i| {
        i.experimental
            .as_ref()
            .and_then(|e| e.video_generate.as_ref())
    })
}

/// `experimental.subagent_depth ?? 1`.
pub fn subagent_depth(entries: &[Entry]) -> u64 {
    experimental(entries)
        .and_then(|e| e.subagent_depth)
        .unwrap_or(1)
}

/// Configured `plugins` items from all documents in order.
pub fn plugins(entries: &[Entry]) -> Vec<&crate::schema::Plugin> {
    documents(entries)
        .flat_map(|(_, i)| i.plugins.iter().flatten())
        .collect()
}

/// Configured `skills` items: union, deduplicated.
pub fn skills(entries: &[Entry]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in documents(entries).flat_map(|(_, i)| i.skills.iter().flatten()) {
        if !out.contains(item) {
            out.push(item.clone());
        }
    }
    out
}
