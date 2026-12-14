//! Not-found errors: "did you mean" suggestions from similar names in the folder and from rerooting
//! the path under the workspace.

use std::path::{Path, PathBuf};

use super::{ListType, ReadError, list_dir};
use crate::file_access::{self, Target};
use crate::tool::{ErrorCause, ToolContext, ToolError};
use crate::util::{self, js};

fn canonical(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    name.nfc()
        .map(|c| match c {
            '\u{00a0}' | '\u{202f}' => ' ',
            '\u{2018}' | '\u{2019}' => '\'',
            other => other,
        })
        .collect()
}

pub(super) fn alternate_path(absolute: &Path) -> Option<PathBuf> {
    let base = canonical(&absolute.file_name()?.to_string_lossy());
    let dir = util::dirname(absolute);
    let matches: Vec<String> = list_dir(&dir)
        .ok()?
        .into_iter()
        .filter(|(name, kind)| *kind == ListType::File && canonical(name) == base)
        .map(|(name, _)| name)
        .collect();
    if matches.len() != 1 {
        return None;
    }
    Some(dir.join(&matches[0]))
}

/// The environment's directory listing, classified like upstream's `listing`: `ENOENT`/`ENOTDIR` mean the folder
/// is missing, anything else (a file, a permission error) is unknown.
enum Listing {
    Found(Vec<String>),
    Missing,
    Unknown,
}

fn listing(path: &Path) -> Listing {
    let missing = |e: &std::io::Error| {
        e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(20)
    };
    match std::fs::metadata(path) {
        Err(e) if missing(&e) => return Listing::Missing,
        Err(_) => return Listing::Unknown,
        Ok(m) if !m.is_dir() => return Listing::Unknown,
        Ok(_) => {}
    }
    match std::fs::read_dir(path) {
        Ok(entries) => Listing::Found(
            entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect(),
        ),
        Err(e) if missing(&e) => Listing::Missing,
        Err(_) => Listing::Unknown,
    }
}

/// Node's `path.extname` of a file name (its `preDotState` scan): from the last `.`, except for names like
/// `.bashrc` and `..`.
pub(super) fn extname(name: &str) -> &str {
    let bytes = name.as_bytes();
    let mut start_dot: Option<usize> = None;
    let mut pre_dot_state = 0i8;
    for index in (0..bytes.len()).rev() {
        if bytes[index] == b'.' {
            if start_dot.is_none() {
                start_dot = Some(index);
            } else if pre_dot_state != 1 {
                pre_dot_state = 1;
            }
        } else if start_dot.is_some() {
            pre_dot_state = -1;
        }
    }
    match start_dot {
        Some(dot)
            if pre_dot_state != 0
                && !(pre_dot_state == 1 && dot + 1 == bytes.len() && dot == 1) =>
        {
            &name[dot..]
        }
        _ => "",
    }
}

/// `stem(name)`: the name without its extension, or the whole name when that would leave nothing.
pub(super) fn stem(name: &str) -> &str {
    let base = &name[..name.len() - extname(name).len()];
    if base.is_empty() { name } else { base }
}

/// Levenshtein distance over UTF-16 code units (`editDistance`).
pub(super) fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<u16> = a.encode_utf16().collect();
    let b: Vec<u16> = b.encode_utf16().collect();
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut current = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            current[j] = (previous[j] + 1)
                .min(current[j - 1] + 1)
                .min(previous[j - 1] + usize::from(a[i - 1] != b[j - 1]));
        }
        previous = current;
    }
    previous[b.len()]
}

/// Ranks a folder's entries against a missing name: same name ignoring case, then same stem with another
/// extension, then one containing the other, then a typo in the stem (`similar`).
pub(super) fn similar(names: &[String], requested: &str) -> Vec<String> {
    let name = requested.to_lowercase();
    let wanted = stem(&name);
    let wanted_len = js::utf16_len(wanted);
    let typos = if wanted_len < 3 {
        0
    } else if wanted_len < 5 {
        1
    } else {
        2
    };
    let tier = |candidate: &str| -> Option<u8> {
        if candidate == name {
            return Some(1);
        }
        // Names that only differ in look-alike characters are what alternatePath recovers or deliberately skips.
        if canonical(candidate) == canonical(&name) {
            return None;
        }
        let found = stem(candidate);
        if found == wanted {
            return Some(2);
        }
        let found_len = js::utf16_len(found);
        if found_len.min(wanted_len) >= 3
            && (candidate.contains(name.as_str())
                || name.contains(candidate)
                || found.contains(wanted)
                || wanted.contains(found))
        {
            return Some(3);
        }
        // Folders can be huge, so skip the distance when the lengths alone rule out a typo.
        if typos > 0
            && found_len.abs_diff(wanted_len) <= typos
            && edit_distance(found, wanted) <= typos
        {
            return Some(4);
        }
        None
    };
    let mut ranked: Vec<(&String, u8, usize)> = names
        .iter()
        .filter(|entry| entry.as_str() != requested)
        .filter_map(|entry| {
            let lower = entry.to_lowercase();
            tier(&lower).map(|rank| (entry, rank, edit_distance(&lower, &name)))
        })
        .collect();
    ranked.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then(a.2.cmp(&b.2))
            .then_with(|| js::locale_compare(a.0, b.0))
    });
    ranked
        .into_iter()
        .take(3)
        .map(|(entry, _, _)| entry.clone())
        .collect()
}

/// Node's `path.isAbsolute` for the platform.
fn is_absolute(input: &str) -> bool {
    Path::new(input).is_absolute()
        || (cfg!(windows) && (input.starts_with('/') || input.starts_with('\\')))
}

/// A path written from the wrong root, such as /Users/me/src/a.ts for a location at /Users/me/repo, usually means
/// <location>/src/a.ts, so check that one path and nothing else (`reroot`).
async fn reroot(ctx: &ToolContext, input: &str, requested: &Target) -> Vec<String> {
    let root = &ctx.directory;
    let parent = util::dirname(root);
    if util::contains(root, &requested.absolute) || !util::contains(&parent, &requested.absolute) {
        return Vec::new();
    }
    let candidate = root.join(util::relative(&parent, &requested.absolute));
    let target = file_access::resolve(ctx, &candidate.to_string_lossy(), None);
    if tokio::fs::metadata(&target.absolute).await.is_err() {
        return Vec::new();
    }
    let request = ctx.permission(
        "read",
        vec![target.resource.clone()],
        Some(vec!["*".into()]),
        None,
    );
    if !ctx.host.permission_allows(request).await {
        return Vec::new();
    }
    vec![if is_absolute(input) || input.starts_with("~/") {
        target.absolute.to_string_lossy().into_owned()
    } else {
        target.resource
    }]
}

fn did_you_mean(suggestions: &[String]) -> Option<String> {
    (!suggestions.is_empty()).then(|| {
        format!(
            "Did you mean one of these?\n{}",
            suggestions
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        )
    })
}

/// A missing folder usually means a removed worktree, a moved directory, or a relative path resolved from the
/// wrong place, so name the first missing folder and its nearest existing parent.
fn missing_folder(input: &str, folder: &Path, moved: Vec<String>) -> ToolError {
    let mut child = folder.to_path_buf();
    let mut parent = util::dirname(folder);
    while parent != child {
        match listing(&parent) {
            Listing::Unknown => break,
            Listing::Found(names) => {
                let child_name = child
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let mut suggestions = moved;
                suggestions.extend(
                    similar(&names, &child_name)
                        .into_iter()
                        .map(|entry| parent.join(entry).to_string_lossy().into_owned()),
                );
                let mut parts = vec![
                    format!("File not found: {input}"),
                    format!(
                        "The folder {} does not exist. The nearest folder that does is {}.",
                        child.display(),
                        parent.display()
                    ),
                ];
                parts.extend(did_you_mean(&suggestions));
                return ToolError::new(parts.join("\n\n"));
            }
            Listing::Missing => {
                child = parent.clone();
                parent = util::dirname(&parent);
            }
        }
    }
    let mut parts = vec![format!("File not found: {input}")];
    parts.extend(did_you_mean(&moved));
    ToolError::new(parts.join("\n\n"))
}

/// `missing`: the not-found failure with the suggestions that might be meant (the rerooted path first).
pub(super) fn missing_with(input: &str, absolute: &Path, moved: Vec<String>) -> ToolError {
    let folder = util::dirname(absolute);
    let mut suggestions = moved;
    match listing(&folder) {
        Listing::Missing => return missing_folder(input, &folder, suggestions),
        Listing::Found(names) => {
            let input_dir = util::dirname_str(input);
            // Node's `path` is win32's on Windows: `\` separates there too.
            let (name, join): (String, fn(&str, &str) -> String) = if cfg!(windows) {
                let name = Path::new(input)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                (name, |dir, entry| {
                    Path::new(dir).join(entry).to_string_lossy().into_owned()
                })
            } else {
                (util::basename(input), util::join_str)
            };
            suggestions.extend(
                similar(&names, &name)
                    .into_iter()
                    .map(|entry| join(&input_dir, &entry)),
            );
        }
        Listing::Unknown => {}
    }
    let mut parts = vec![format!("File not found: {input}")];
    parts.extend(did_you_mean(&suggestions));
    ToolError::new(parts.join("\n\n"))
}

pub(super) async fn missing(ctx: &ToolContext, input: &str, requested: &Target) -> ToolError {
    let moved = reroot(ctx, input, requested).await;
    missing_with(input, &requested.absolute, moved)
}

pub(super) fn map_read_error(error: ReadError, input_path: &str) -> ToolError {
    match &error {
        ReadError::Binary { .. }
        | ReadError::MediaLimit { .. }
        | ReadError::PathKind { .. }
        | ReadError::DirectoryOffset { .. } => {
            let message = error.message();
            ToolError::with_cause(message.clone(), ErrorCause::Error(message))
        }
        other => ToolError::with_cause(
            format!("Unable to read {input_path}"),
            ErrorCause::Error(other.message()),
        ),
    }
}
