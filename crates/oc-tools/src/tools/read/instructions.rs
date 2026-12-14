//! `InstructionDiscovery`: the AGENTS.md / CLAUDE.md files a read pulls in from the target's
//! ancestor directories.

use std::path::{Path, PathBuf};

use crate::util;

/// `InstructionDiscovery.filenames`: CLAUDE.md stands in for AGENTS.md in a directory that has none.
pub fn instruction_filenames(claude: bool) -> &'static [&'static str] {
    if claude {
        &["AGENTS.md", "CLAUDE.md"]
    } else {
        &["AGENTS.md"]
    }
}

/// `InstructionDiscovery.preferAgents`: drops each CLAUDE.md whose directory also has an AGENTS.md among `found`.
pub fn prefer_agents(found: Vec<PathBuf>) -> Vec<PathBuf> {
    let agents: Vec<PathBuf> = found
        .iter()
        .filter(|f| f.file_name().is_some_and(|n| n == "AGENTS.md"))
        .cloned()
        .collect();
    found
        .into_iter()
        .filter(|file| {
            file.file_name().is_none_or(|n| n != "CLAUDE.md")
                || !agents.contains(&util::dirname(file).join("AGENTS.md"))
        })
        .collect()
}

/// Discover nested AGENTS.md (or CLAUDE.md, with `claude`) files between the read target and the Location root.
pub(super) fn discover_agents(
    target: &Path,
    directory: &Path,
    listing: bool,
    claude: bool,
) -> Vec<PathBuf> {
    let resolved = PathBuf::from(crate::file_mutation::fs_resolve(target));
    let root = PathBuf::from(crate::file_mutation::fs_resolve(directory));
    let mut current = if listing {
        resolved.clone()
    } else {
        util::dirname(&resolved)
    };
    let mut found = Vec::new();
    loop {
        for name in instruction_filenames(claude) {
            let candidate = current.join(name);
            if candidate.is_file() {
                found.push(candidate);
            }
        }
        if current == root {
            break;
        }
        match current.parent() {
            Some(parent) if parent != current => current = parent.to_path_buf(),
            _ => break,
        }
    }
    prefer_agents(found)
        .into_iter()
        .map(|f| PathBuf::from(crate::file_mutation::fs_resolve(&f)))
        .filter(|file| !util::contains(&util::dirname(file), &root) && *file != resolved)
        .collect()
}
