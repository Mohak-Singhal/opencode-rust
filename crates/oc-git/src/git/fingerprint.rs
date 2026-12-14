//! Detect changes to repository metadata and configuration.

use std::path::{Path, PathBuf};

use once_cell::sync::Lazy;
use regex::Regex;

use super::{mtime_ms, p, s};

fn stamp(target: &Path) -> String {
    let Ok(info) = std::fs::metadata(target) else {
        return s("missing");
    };
    let kind = if info.is_file() {
        "File"
    } else if info.is_dir() {
        "Directory"
    } else {
        "Other"
    };
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt;
        info.ino().to_string()
    };
    #[cfg(not(unix))]
    let ino = String::new();
    format!("{kind}:{ino}:{}:{}", info.len(), mtime_ms(&info))
}

fn read_text(target: &Path) -> Option<String> {
    std::fs::read_to_string(target).ok()
}

static GITDIR_LINE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?m)^gitdir:\s*(.+)$").expect("constant regex"));

/// `repo.fingerprint`. Covers linked worktrees (gitdir file + commondir), HEAD and the ref it
/// points at, loose/packed/reftable refs, repository/worktree/global/XDG/system config, and the
/// cached `opencode` project id, so external `git init`, a first commit or `git remote` edits
/// change the stamp.
pub fn fingerprint(dot_git: &Path) -> Option<String> {
    let dot = std::fs::metadata(dot_git).ok()?;
    if !dot.is_file() && !dot.is_dir() {
        return None;
    }
    let git_file = if dot.is_file() {
        let text = read_text(dot_git)?;
        Some(
            GITDIR_LINE
                .captures(&text)?
                .get(1)?
                .as_str()
                .trim()
                .to_string(),
        )
    } else {
        None
    };
    let git_dir = match git_file.filter(|file| !file.is_empty()) {
        Some(file) => {
            let resolved = crate::paths::resolve(dot_git.parent().unwrap_or(Path::new("/")), &file);
            oc_util::fs::canonicalize(&resolved).unwrap_or(resolved)
        }
        None => dot_git.to_path_buf(),
    };
    let common_dir = match read_text(&git_dir.join("commondir")).map(|text| text.trim().to_string())
    {
        Some(commondir) if !commondir.is_empty() => {
            let resolved = crate::paths::resolve(&git_dir, &commondir);
            oc_util::fs::canonicalize(&resolved).unwrap_or(resolved)
        }
        _ => git_dir.clone(),
    };
    let head = read_text(&git_dir.join("HEAD"))?.trim().to_string();
    let reference = head
        .strip_prefix("ref:")
        .map(|rest| rest.trim().to_string());
    let env = |key: &str| std::env::var(key).ok().filter(|value| !value.is_empty());
    let home = env("HOME").map(PathBuf::from).unwrap_or_default();
    let nosystem = ["1", "true", "yes", "on"].contains(
        &std::env::var("GIT_CONFIG_NOSYSTEM")
            .unwrap_or_default()
            .to_lowercase()
            .as_str(),
    );
    let mut files = vec![
        git_dir.join("HEAD"),
        common_dir.join("config"),
        common_dir.join("config.worktree"),
        git_dir.join("config.worktree"),
        common_dir.join("packed-refs"),
        common_dir.join("reftable").join("tables.list"),
        common_dir.join("opencode"),
    ];
    if let Some(reference) = &reference {
        files.push(common_dir.join(reference));
        files.push(git_dir.join(reference));
    }
    files.push(
        env("GIT_CONFIG_GLOBAL")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".gitconfig")),
    );
    files.push(
        env("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join("git")
            .join("config"),
    );
    if !nosystem {
        files.push(
            env("GIT_CONFIG_SYSTEM")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/etc/gitconfig")),
        );
    }
    let stamps: Vec<String> = std::iter::once(dot_git)
        .chain(files.iter().map(PathBuf::as_path))
        .map(stamp)
        .collect();
    let parts: Vec<String> = [p(&git_dir), p(&common_dir), head]
        .into_iter()
        .chain(files.iter().map(|file| p(file)))
        .chain(stamps)
        .collect();
    Some(parts.join("\0"))
}
