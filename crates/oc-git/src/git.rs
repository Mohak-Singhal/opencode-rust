//! Port of `packages/core/src/git.ts`: repository discovery, remote/history queries, sync for the
//! repository cache, worktrees, and the snapshot store (index refresh, trees, diffs, restore, packing).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

mod fingerprint;
mod pack_index;
mod path_batch;

pub use fingerprint::fingerprint;
pub use pack_index::pack_index_object_ids;
pub use path_batch::{can_batch_restore, path_groups};

mod capture;
mod index;
mod objects;
mod repo;
mod support;
mod tree;
mod worktrees;

#[cfg(test)]
use support::retry_concurrent_object_write;
use support::{js_len, mtime_ms, p, s};
pub use support::{literal_pathspec, nuls, unique_suffix};

/// Included from `$GIT_DIR/config` via `include.path`; OpenCode owns this file entirely.
pub const SNAPSHOT_CONFIG_FILE: &str = "opencode.gitconfig";
pub const SNAPSHOT_CONFIG_INCLUDE: &str = "[include]\n\tpath = opencode.gitconfig\n";
pub const SNAPSHOT_CONFIG: &str = "[core]\n\tautocrlf = false\n\tlongpaths = true\n\tsymlinks = true\n\tfsmonitor = false\n\tuntrackedCache = true\n\t# A split index cannot name its shared file once manyFiles skips index checksums.\n\tsplitIndex = false\n[feature]\n\tmanyFiles = true\n[index]\n\tversion = 4\n\tthreads = true\n";

pub const TEMPORARY_INDEX_PREFIX: &str = "index.opencode-";
/// Room for paths on one Git command line after the Git path, repository flags, and quoting.
pub const ARGUMENT_BUDGET: usize = if cfg!(windows) { 24_000 } else { 128 * 1024 };
pub const LOOSE_OBJECT_LIMIT: usize = 2048;
pub const PACK_COUNT_LIMIT: usize = 16;
const HOUR_MS: u128 = 60 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Repository {
    pub worktree: PathBuf,
    pub git_directory: PathBuf,
    pub common_directory: PathBuf,
}

/// A Git tree object ID (40 or 64 hex characters).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
#[derive(Default)]
pub struct TreeId(pub String);

impl TreeId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for TreeId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for TreeId {
    fn from(value: &str) -> Self {
        TreeId(value.to_string())
    }
}

impl From<String> for TreeId {
    fn from(value: String) -> Self {
        TreeId(value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Clone,
    Fetch,
    Checkout,
    Reset,
    Create,
    Refresh,
    WriteTree,
    ListFiles,
    Diff,
    Restore,
    Pack,
}

impl Operation {
    pub fn as_str(self) -> &'static str {
        match self {
            Operation::Clone => "clone",
            Operation::Fetch => "fetch",
            Operation::Checkout => "checkout",
            Operation::Reset => "reset",
            Operation::Create => "create",
            Operation::Refresh => "refresh",
            Operation::WriteTree => "write_tree",
            Operation::ListFiles => "list_files",
            Operation::Diff => "diff",
            Operation::Restore => "restore",
            Operation::Pack => "pack",
        }
    }
}

/// (spawn failure, filesystem error).
#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct OperationError {
    pub operation: Operation,
    pub message: String,
    pub directory: Option<PathBuf>,
    pub cause: Option<String>,
}

impl OperationError {
    pub fn new(operation: Operation, directory: Option<&Path>, message: impl Into<String>) -> Self {
        OperationError {
            operation,
            message: message.into(),
            directory: directory.map(Path::to_path_buf),
            cause: None,
        }
    }
    fn caused(
        operation: Operation,
        directory: &Path,
        message: impl Into<String>,
        cause: impl ToString,
    ) -> Self {
        OperationError {
            operation,
            message: message.into(),
            directory: Some(directory.to_path_buf()),
            cause: Some(cause.to_string()),
        }
    }
    pub const TAG: &'static str = "Git.OperationError";
}

/// `Git.CommandError`: Git could not answer (the spawn failed or it exited with an unexpected status).
#[derive(Debug, Clone, thiserror::Error)]
#[error("git {} failed", args.join(" "))]
pub struct CommandError {
    pub args: Vec<String>,
    pub exit_code: Option<i32>,
    pub cause: Option<String>,
}

impl CommandError {
    pub const TAG: &'static str = "Git.CommandError";
}

/// `stamp`: `<type>:<ino>:<size>:<mtime ms>` of a path, or `missing`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorktreeKind {
    Main,
    Linked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Worktree {
    pub directory: PathBuf,
    pub kind: WorktreeKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorktreeOperation {
    Create,
    Remove,
    List,
}

/// `Git.WorktreeError`.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct WorktreeError {
    pub operation: WorktreeOperation,
    pub message: String,
    pub directory: Option<PathBuf>,
    pub force_required: Option<bool>,
    pub cause: Option<String>,
}

impl WorktreeError {
    pub const TAG: &'static str = "Git.WorktreeError";
}

#[derive(Debug, Clone)]
pub struct CaptureInput {
    pub repository: Repository,
    pub scopes: Vec<String>,
    /// Source repository whose ignore rules decide which paths are recorded. Its index also
    /// rebuilds an unreadable snapshot index without rehashing every tracked file.
    pub ignores: Option<Repository>,
    pub maximum_untracked_file_bytes: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RefreshResult {
    pub skipped: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct CloneInput {
    pub remote: String,
    pub directory: PathBuf,
    pub branch: Option<String>,
    pub depth: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct FetchBranchInput {
    pub remote: Option<String>,
    pub branch: String,
    pub force: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct CheckoutInput {
    pub remote: Option<String>,
    pub branch: String,
    pub reset: Option<bool>,
}

#[derive(Debug, Clone, Default)]
pub struct DiffInput {
    pub from: TreeId,
    pub to: TreeId,
    pub context: Option<u64>,
    pub paths: Option<Vec<String>>,
}

struct Changes {
    tracked: Vec<String>,
    untracked: Vec<String>,
}

#[derive(Clone)]
struct LastCapture {
    fingerprint: String,
    tree: TreeId,
}

struct OpOutput {
    text: String,
    truncated: bool,
}

#[derive(Default)]
struct RepoOptions<'a> {
    stdin: Option<Vec<u8>>,
    max_output_bytes: Option<usize>,
    index: Option<&'a Path>,
}

#[derive(Default)]
struct Inner {
    locks: Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>,
    /// A clean capture returns the tree last written from the exact index it scanned.
    last_captures: Mutex<HashMap<PathBuf, LastCapture>>,
    prepared_stores: Mutex<HashSet<PathBuf>>,
    /// Captures queued behind the store lock that have not started yet, by capture key.
    pending_captures: Mutex<HashMap<String, PendingCapture>>,
    pending_ids: std::sync::atomic::AtomicU64,
    /// Untracked files skipped for size, per store, by path, with the stamp they had when skipped.
    oversized: Mutex<HashMap<PathBuf, HashMap<String, String>>>,
}

type CaptureResult = Option<Result<TreeId, OperationError>>;

struct PendingCapture {
    id: u64,
    receiver: tokio::sync::watch::Receiver<CaptureResult>,
}

/// Forgets a pending capture once it starts (or is dropped), unless a newer one replaced it.
struct PendingGuard {
    inner: Arc<Inner>,
    key: String,
    id: u64,
}

impl PendingGuard {
    fn release(&self) {
        let mut pending = self.inner.pending_captures.lock();
        if pending
            .get(&self.key)
            .is_some_and(|entry| entry.id == self.id)
        {
            pending.remove(&self.key);
        }
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.release();
    }
}

/// The `Git` service. Cheap to clone; clones share the in-process locks and capture caches.
#[derive(Clone, Default)]
pub struct Git {
    inner: Arc<Inner>,
}

impl Git {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock_for(&self, repository: &Repository) -> Arc<tokio::sync::Mutex<()>> {
        self.inner
            .locks
            .lock()
            .entry(repository.git_directory.clone())
            .or_default()
            .clone()
    }
}

/// `vcs.ts` branch-metadata filter for git: a file named `HEAD` inside the (realpath'd) common dir.
pub fn is_branch_metadata(store: &Path, file: &Path) -> bool {
    file.file_name().is_some_and(|name| name == "HEAD") && crate::paths::contains(store, file)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod retry_tests;
