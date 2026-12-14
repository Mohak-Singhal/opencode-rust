//! Group paths safely for Git restore commands.

use std::collections::HashSet;

use super::{ARGUMENT_BUDGET, js_len};

/// Paths whose restore operations commute: none inside another, and every segment printable
/// ASCII that no platform rewrites.
pub fn can_batch_restore(files: &[String]) -> bool {
    let canonical = files.iter().all(|file| {
        file.split('/').all(|part| {
            !part.is_empty()
                && part.bytes().all(|b| (0x20..=0x7e).contains(&b))
                && !part.contains(['\\', ':'])
                && !part.ends_with(['.', ' '])
        })
    });
    if !canonical {
        return false;
    }
    let folded: HashSet<String> = files.iter().map(|f| f.to_lowercase()).collect();
    if folded.len() != files.len() {
        return false;
    }
    files.iter().all(|file| {
        let lower = file.to_lowercase();
        let parts: Vec<&str> = lower.split('/').collect();
        (1..parts.len()).all(|index| !folded.contains(&parts[..index].join("/")))
    })
}

/// Groups sorted like Git's output, each fitting the argument budget (3 extra per path for quoting).
pub fn path_groups(paths: &[String]) -> Vec<Vec<String>> {
    let mut sorted = paths.to_vec();
    sorted.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    let mut groups: Vec<Vec<String>> = Vec::new();
    let mut length = 0usize;
    for file in sorted {
        let cost = js_len(&file) + 3;
        match groups.last_mut() {
            Some(current) if length + cost <= ARGUMENT_BUDGET => {
                current.push(file);
                length += cost;
            }
            _ => {
                groups.push(vec![file]);
                length = cost;
            }
        }
    }
    groups
}
