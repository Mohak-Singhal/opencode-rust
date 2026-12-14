//! Port of the git VCS provider `packages/core/src/plugin/vcs/git.ts` (`opencode.vcs.git`) plus the
//! provider-independent parts of `packages/core/src/vcs.ts` (diff budget, branch-metadata filter).
//!
//! [`GitVcs`] is the adapter oc-core's `Vcs` service calls: `info`, `base`, `branches`, `status`,
//! `diff`, and `init`. Listing commands run in the Location directory with pathspec `.`; per-file
//! commands run from the worktree root because git lists root-relative paths.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use oc_schema::types::{FileDiff, FileStatus as Kind};

use crate::patch::{self, MAX_TOTAL_PATCH_BYTES};
use crate::process::{self, RunOptions};

mod diff;
mod refs;
mod runner;
mod status;

use runner::{Runner, sv};
#[cfg(test)]
use runner::{kind, numstat};

// ---------------------------------------------------------------------------- schema (`schema/src/vcs.ts`)

/// `Vcs.Branch`
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Branch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

/// `Vcs.Info`
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Info {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    pub branch: Branch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BaseSource {
    Reflog,
    Default,
}

/// `Vcs.Base`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Base {
    pub name: String,
    #[serde(rename = "ref")]
    pub reference: String,
    pub source: BaseSource,
}

/// `Vcs.Mode`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Working,
    Branch,
    Committed,
}

/// `Vcs.Untracked`: how a diff lists untracked files, one by one or each untracked folder as one
/// `dir/` entry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UntrackedMode {
    #[default]
    Files,
    Folders,
}

impl UntrackedMode {
    pub fn as_str(self) -> &'static str {
        match self {
            UntrackedMode::Files => "files",
            UntrackedMode::Folders => "folders",
        }
    }
}

/// Entries a folder listing shows, and checks per Git call.
pub const MAX_FOLDER_ENTRIES: usize = 500;
/// Entries a folder listing checks before it stops and reports that more were not checked.
pub const MAX_FOLDER_SCAN: usize = 5_000;
/// Time a folder listing spends checking before it stops.
pub const MAX_FOLDER_SCAN_MS: u128 = 1_000;

/// `Vcs.FileStatus`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VcsFileStatus {
    pub file: String,
    pub additions: u64,
    pub deletions: u64,
    pub status: Kind,
}

/// `Vcs.DiffError`
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct DiffError {
    pub message: String,
}

impl DiffError {
    pub const TAG: &'static str = "Vcs.DiffError";
    fn new(message: impl Into<String>) -> Self {
        DiffError {
            message: message.into(),
        }
    }
}

/// Failure message of a provider's `init`.
pub const INIT_FAILED_MESSAGE: &str = "Git initialization failed";
/// `Vcs.base` failure message when a provider error is not a `DiffError`.
pub const BASE_FAILED_MESSAGE: &str = "VCS provider could not resolve a review base";
/// `Vcs.diff` failure message when a provider error is not a `DiffError`.
pub const DIFF_FAILED_MESSAGE: &str = "VCS provider could not produce a diff";

#[derive(Debug, Clone, Default)]
pub struct DiffOptions {
    /// Context lines; `None` means [`PATCH_CONTEXT_LINES`] (full file).
    pub context: Option<u64>,
    pub base: Option<String>,
    /// `None` means [`UntrackedMode::Files`].
    pub untracked: Option<UntrackedMode>,
}

#[derive(Debug, Clone, Default)]
pub struct BranchOptions {
    pub search: Option<String>,
    pub limit: Option<u64>,
}

// ---------------------------------------------------------------------------- vcs.ts helpers

/// `Vcs.diff` total budget: once 10 MB of patches have been returned, later files get `emptyPatch`.
pub fn apply_total_patch_budget(rows: Vec<FileDiff>) -> Vec<FileDiff> {
    let mut total = 0usize;
    rows.into_iter()
        .map(|mut row| {
            let bytes = row.patch.len();
            if total + bytes > MAX_TOTAL_PATCH_BYTES {
                row.patch = patch::empty_patch(&row.file);
            } else {
                total += bytes;
            }
            row
        })
        .collect()
}

/// `vcs.ts` git branch-metadata filter: a file named `HEAD` inside the realpath of the store.
pub fn is_branch_metadata(store: &Path, file: &Path) -> bool {
    crate::git::is_branch_metadata(store, file)
}

/// Approximates JS `String.prototype.localeCompare` (ICU root collation) for file paths:
/// punctuation < digits < letters, letters compared case-insensitively first, then lowercase
/// before uppercase, then code points.
pub fn locale_compare(a: &str, b: &str) -> Ordering {
    fn class(c: char) -> u8 {
        if c.is_alphabetic() {
            2
        } else if c.is_numeric() {
            1
        } else {
            0
        }
    }
    let primary = |s: &str| -> Vec<(u8, String)> {
        s.chars()
            .map(|c| (class(c), c.to_lowercase().collect::<String>()))
            .collect()
    };
    primary(a)
        .cmp(&primary(b))
        .then_with(|| {
            let tertiary = |s: &str| -> Vec<bool> { s.chars().map(|c| c.is_uppercase()).collect() };
            tertiary(a).cmp(&tertiary(b))
        })
        .then_with(|| a.cmp(b))
}

/// One default branch: `name` (e.g. `main`) and `ref` (e.g. `origin/main`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultBranch {
    pub name: String,
    pub reference: String,
}

/// The git VCS adapter for one Location.
#[derive(Debug, Clone)]
pub struct GitVcs {
    /// `location.directory`
    pub directory: PathBuf,
    /// `location.project.directory`
    pub worktree: PathBuf,
}

impl GitVcs {
    pub const ID: &'static str = "git";
    pub const NAME: &'static str = "Git";

    pub fn new(directory: impl Into<PathBuf>, worktree: impl Into<PathBuf>) -> Self {
        GitVcs {
            directory: directory.into(),
            worktree: worktree.into(),
        }
    }

    fn runner(&self) -> Runner {
        Runner::default()
    }

    /// Provider `init`: plain `git init` in the worktree (no config prefix).
    pub async fn init(worktree: &Path) -> Result<(), DiffError> {
        let result = process::run(worktree, &sv(&["init"]), RunOptions::default()).await;
        match result {
            Ok(result) if result.exit_code == 0 => Ok(()),
            _ => Err(DiffError::new(INIT_FAILED_MESSAGE)),
        }
    }

    /// `info()`: current branch and default branch name. The `Vcs` service sets `provider`.
    pub async fn info(&self) -> Info {
        let (current, root) = tokio::join!(self.current_branch(), self.default_branch());
        Info {
            provider: None,
            branch: Branch {
                current,
                default: root.map(|r| r.name),
            },
        }
    }
}

#[cfg(test)]
mod tests;
