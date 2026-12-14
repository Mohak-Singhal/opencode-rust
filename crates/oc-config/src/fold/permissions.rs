//! Permission rules: path expansion and the folded ruleset.

use std::path::Path;

use oc_schema::types::PermissionRule;

use crate::schema::{Entry, Ruleset};

use super::documents;

/// Actions whose resources are filesystem paths and get `~`/`$HOME` expansion.
pub const PATH_ACTIONS: [&str; 3] = ["external_directory", "read", "edit"];

/// `path.posix.normalize`: `.` and `..` segments and repeated slashes resolved; a trailing slash is kept.
fn posix_normalize(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|p| *p != "..") => {
                parts.pop();
            }
            ".." if absolute => {}
            part => parts.push(part),
        }
    }
    let mut out = format!("{}{}", if absolute { "/" } else { "" }, parts.join("/"));
    if out.is_empty() {
        out.push('.');
    }
    if path.ends_with('/') && !out.ends_with('/') {
        out.push('/');
    }
    out
}

/// `expandHome`: `~`, `$HOME`, `~/…`, `$HOME/…`, `$HOME\…`.
pub fn expand_home(resource: &str, home: &Path) -> String {
    if resource == "~" || resource == "$HOME" {
        return home.to_string_lossy().to_string();
    }
    let relative = resource
        .strip_prefix("~/")
        .or_else(|| resource.strip_prefix("$HOME/"))
        .or_else(|| resource.strip_prefix("$HOME\\"));
    match relative {
        Some(rel) => {
            let home_str = home.to_string_lossy();
            if home_str.starts_with('/') {
                // `path.posix.join`, on every platform.
                posix_normalize(&format!("{home_str}/{rel}"))
            } else {
                // path.win32.join
                let joined = format!(
                    "{}\\{}",
                    home_str.trim_end_matches(['\\', '/']),
                    rel.replace('/', "\\")
                );
                joined
            }
        }
        None => resource.to_string(),
    }
}

/// Expand path-like permission resources.
pub fn expand_permissions(rules: &[PermissionRule], home: &Path) -> Ruleset {
    rules
        .iter()
        .map(|r| {
            if PATH_ACTIONS.contains(&r.action.as_str()) {
                PermissionRule {
                    resource: expand_home(&r.resource, home),
                    ..r.clone()
                }
            } else {
                r.clone()
            }
        })
        .collect()
}

/// Top-level `permissions` concatenated across documents and expanded.
pub fn permissions(entries: &[Entry], home: &Path) -> Ruleset {
    let rules: Vec<PermissionRule> = documents(entries)
        .flat_map(|(_, i)| i.permissions.iter().flatten().cloned())
        .collect();
    expand_permissions(&rules, home)
}
