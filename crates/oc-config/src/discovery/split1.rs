use super::*;

/// Debounce applied to reload requests and to domain plugin rebuilds.
pub const DEBOUNCE_MS: u64 = 100;
/// Wellknown refresh period when any wellknown source exists.
pub const WELLKNOWN_REFRESH_MS: u64 = 10 * 60 * 1000;
/// One watch the core should maintain (`Watcher.WatchInput`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum WatchTarget {
    /// Recursive watch of a config root.
    Directory {
        path: PathBuf,
        #[serde(rename = "type")]
        kind: DirectoryKind,
        ignore: Vec<String>,
    },
    /// Non-recursive watch of `path` reporting only the listed child names.
    Entries {
        path: PathBuf,
        #[serde(rename = "type")]
        kind: EntriesKind,
        names: Vec<String>,
    },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DirectoryKind {
    Directory,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EntriesKind {
    Entries,
}
impl WatchTarget {
    /// Reconciliation key (`JSON.stringify(target)`).
    pub fn key(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
    pub fn path(&self) -> &Path {
        match self {
            WatchTarget::Directory { path, .. } | WatchTarget::Entries { path, .. } => path,
        }
    }
}
/// `ConfigWatch.plan`: recursive watches on the global dir and present `.opencode` dirs, plus a
/// parent `entries` watch for every other candidate not inside a watched directory.
pub fn plan(sources: &Sources) -> Vec<WatchTarget> {
    let mut directories: Vec<PathBuf> = sources
        .system
        .iter()
        .filter(|r| r.present)
        .map(|r| r.path.clone())
        .collect();
    directories.extend(sources.global.iter().cloned());
    directories.extend(
        sources
            .project
            .iter()
            .filter(|r| r.present)
            .map(|r| r.path.clone()),
    );
    let mut files: Vec<PathBuf> = sources.system.iter().map(|r| r.path.clone()).collect();
    files.extend(sources.direct.iter().cloned());
    files.extend(sources.project.iter().map(|r| r.path.clone()));
    files.extend(sources.claude.iter().cloned());
    files.extend(sources.agents.iter().cloned());
    files.extend(sources.explicit.iter().cloned());
    let mut parents: Vec<(PathBuf, Vec<String>)> = Vec::new();
    for file in files {
        if directories.iter().any(|d| &file != d && contains(d, &file)) {
            continue;
        }
        let parent = file
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("/"));
        let name = file
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        match parents.iter_mut().find(|(p, _)| p == &parent) {
            Some((_, names)) => names.push(name),
            None => parents.push((parent, vec![name])),
        }
    }
    let mut out: Vec<WatchTarget> = directories
        .into_iter()
        .map(|path| WatchTarget::Directory {
            path,
            kind: DirectoryKind::Directory,
            ignore: WATCH_IGNORE.iter().map(|s| s.to_string()).collect(),
        })
        .collect();
    for (path, names) in parents {
        let mut names = dedupe(names.into_iter().map(PathBuf::from).collect())
            .into_iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>();
        names.sort();
        out.push(WatchTarget::Entries {
            path,
            kind: EntriesKind::Entries,
            names,
        });
    }
    // Map semantics: later duplicates replace earlier ones under the same key.
    let mut unique: Vec<WatchTarget> = Vec::new();
    for target in out {
        if let Some(i) = unique.iter().position(|t| t.key() == target.key()) {
            unique[i] = target;
        } else {
            unique.push(target);
        }
    }
    unique
}
