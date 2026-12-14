//! Free helpers shared by the Git service: argument shaping, process execution, filesystem
//! utilities, temp-file guards and failure-message formatting.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use once_cell::sync::Lazy;
use regex::Regex;

use crate::process::{self, RunOptions, RunResult};

use super::{CaptureInput, Operation, OperationError, Repository};

/// On Windows, Git exits non-zero instead of reusing a loose object that another process is finalizing at the same
/// moment. Objects are content-addressed, so one of at most two retries (50 ms apart) finds that copy in place.
/// Only a Git exit is retried, never a failure to start Git, and other platforms fail on the first attempt
/// (`retryConcurrentObjectWrite`, bc5ebf00a).
pub(super) async fn retry_concurrent_object_write<T, F, Fut>(
    retry: bool,
    mut run: F,
) -> Result<T, OperationError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, OperationError>>,
{
    let mut retries = 0;
    loop {
        match run().await {
            Err(error) if retry && retries < 2 && error.cause.is_none() => {
                retries += 1;
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            result => return result,
        }
    }
}

/// `Git.OperationError`. `cause` is set when the failure did not come from Git's exit status

pub(super) fn s(value: &str) -> String {
    value.to_string()
}

pub(super) fn p(value: &Path) -> String {
    value.to_string_lossy().into_owned()
}

/// Split NUL-terminated git output into its records.
pub fn nuls(text: &str) -> Vec<String> {
    text.split('\0')
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

/// Pathspec magic that matches exactly one path.
pub fn literal_pathspec(file: &str) -> String {
    format!(":(literal){file}")
}

pub(super) fn js_len(value: &str) -> usize {
    value.encode_utf16().count()
}

pub(super) fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

pub(super) fn mtime_ms(meta: &std::fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// `${process.pid}-${Math.random().toString(36).slice(2)}`
pub fn unique_suffix() -> String {
    const ALPHABET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let random: String = (0..11)
        .map(|_| ALPHABET[rand::random_range(0..36)] as char)
        .collect();
    format!("{}-{}", std::process::id(), random)
}

pub(super) static TREE_ID: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[0-9a-f]{40,64}$").expect("constant regex"));
pub(super) static TREE_ENTRY_PREFIX: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\d+\s+\w+\s+[0-9a-f]+\t").expect("constant regex"));
pub(super) static TREE_ENTRY: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?s)^\d+ \w+ [0-9a-f]+\t(.*)$").expect("constant regex"));
pub(super) static FANOUT: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[0-9a-f]{2}$").expect("constant regex"));
pub(super) static LOOSE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[0-9a-f]{38}$|^[0-9a-f]{62}$").expect("constant regex"));
pub(super) static FORCE_REQUIRED: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)contains modified or untracked files|is dirty").expect("constant regex")
});

pub(super) fn repository_args(repository: &Repository, args: Vec<String>) -> Vec<String> {
    let mut out = vec![
        s("--git-dir"),
        p(&repository.git_directory),
        s("--work-tree"),
        p(&repository.worktree),
    ];
    out.extend(args);
    out
}

pub(super) async fn execute(cwd: &Path, args: Vec<String>) -> std::io::Result<RunResult> {
    process::run(cwd, &args, RunOptions::default()).await
}

/// `run()`: any spawn failure becomes exit code 1 with empty output.
pub(super) async fn run(cwd: &Path, args: Vec<String>) -> RunResult {
    execute(cwd, args).await.unwrap_or(RunResult {
        exit_code: 1,
        stdout: Vec::new(),
        stderr: Vec::new(),
        stdout_truncated: false,
    })
}

pub(super) async fn exists(path: &Path) -> bool {
    tokio::fs::try_exists(path).await.unwrap_or(false)
}

/// `fs.remove(path, { recursive: true, force: true })`.
pub(super) async fn remove_recursive(path: &Path) -> std::io::Result<()> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(meta) if meta.is_dir() => tokio::fs::remove_dir_all(path).await,
        Ok(_) => tokio::fs::remove_file(path).await,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub(super) async fn remove_file_force(path: &Path) {
    let _ = tokio::fs::remove_file(path).await;
}

/// A copied index must keep the timestamp Git uses to detect racily clean entries.
/// [`copy_index`] on the blocking pool, for callers on the async runtime.
pub(super) async fn copy_index_async(from: &Path, to: &Path) -> std::io::Result<()> {
    let (from, to) = (from.to_path_buf(), to.to_path_buf());
    tokio::task::spawn_blocking(move || copy_index(&from, &to))
        .await
        .map_err(std::io::Error::other)?
}

pub(super) fn copy_index(from: &Path, to: &Path) -> std::io::Result<()> {
    let info = std::fs::metadata(from)?;
    std::fs::copy(from, to)?;
    if let Ok(mtime) = info.modified() {
        let atime = info.accessed().unwrap_or(mtime);
        if let Ok(file) = std::fs::File::options().write(true).open(to) {
            let _ = file.set_times(
                std::fs::FileTimes::new()
                    .set_accessed(atime)
                    .set_modified(mtime),
            );
        }
    }
    Ok(())
}

/// Git only replaces an index by renaming a new file into place, so every write changes its inode.
pub(super) fn index_fingerprint(file: &Path) -> Option<String> {
    let info = std::fs::metadata(file).ok()?;
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt;
        info.ino().to_string()
    };
    #[cfg(not(unix))]
    let ino = String::new();
    Some(format!("{}:{}:{}", ino, info.len(), mtime_ms(&info)))
}

/// Removes a temporary file when dropped, including on cancellation.
pub(super) struct TempGuard(pub(super) PathBuf);

impl Drop for TempGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub(super) struct TempDirGuard(pub(super) PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(super) async fn oversized(path: PathBuf, item: String, maximum: u64) -> Option<String> {
    match tokio::fs::metadata(path).await {
        Ok(info) if info.is_file() && info.len() > maximum => Some(item),
        _ => None,
    }
}

/// `oversizedStamp`: `<size>:<mtime ms>` for an untracked file still over the capture's size limit.
pub(super) async fn oversized_stamp(input: &CaptureInput, file: &str) -> Option<String> {
    let maximum = input.maximum_untracked_file_bytes.filter(|max| *max > 0)?;
    let info = tokio::fs::metadata(input.repository.worktree.join(file))
        .await
        .ok()?;
    (info.is_file() && info.len() > maximum).then(|| format!("{}:{}", info.len(), mtime_ms(&info)))
}

pub(super) async fn embedded_repository(dotgit: PathBuf, item: String) -> Option<String> {
    if exists(&dotgit).await {
        Some(item)
    } else {
        None
    }
}

/// `Number(text)` for git's numstat columns.
pub(super) fn js_number(text: &str) -> u64 {
    text.trim().parse::<u64>().unwrap_or(0)
}

pub(super) fn failure_message(result: &RunResult, operation: Operation) -> String {
    let stderr = result.stderr_text();
    let stdout = result.text();
    [stderr.trim(), stdout.trim()]
        .into_iter()
        .find(|v| !v.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Git {} failed", operation.as_str()))
}
