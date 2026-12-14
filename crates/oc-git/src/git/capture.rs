//! Snapshot capture: single-flight capture per store, index recovery, snapshot config and
//! temporary-index sweeping.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use futures::StreamExt;

use super::support::{
    TempGuard, exists, index_fingerprint, literal_pathspec, now_ms, oversized_stamp, p,
    remove_file_force, s, unique_suffix,
};
use super::{
    CaptureInput, Git, HOUR_MS, LastCapture, Operation, OperationError, PendingCapture,
    PendingGuard, RepoOptions, Repository, SNAPSHOT_CONFIG, SNAPSHOT_CONFIG_FILE,
    TEMPORARY_INDEX_PREFIX, TreeId,
};

impl Git {
    /// Changes are listed against the temporary index they are written to, never the store's index.
    async fn attempt_capture(&self, input: &CaptureInput) -> Result<TreeId, OperationError> {
        let repository = &input.repository;
        let source_exclude = input
            .ignores
            .as_ref()
            .map(|ignores| ignores.common_directory.join("info").join("exclude"));
        let exclude_from = match source_exclude {
            Some(file) if exists(&file).await => Some(file),
            _ => None,
        };
        let exclude_from = exclude_from.as_deref();
        let (tree, installed) = self
            .with_temporary_index(repository, |index| async move {
                let scanned = index_fingerprint(&index);
                let listings: Vec<_> = input
                    .scopes
                    .iter()
                    .map(|scope| self.list_changes(repository, scope, Some(&index), exclude_from))
                    .collect();
                let changes = futures::future::try_join_all(listings).await?;
                let last = self
                    .inner
                    .last_captures
                    .lock()
                    .get(&repository.git_directory)
                    .cloned();
                let untracked: Vec<String> = changes
                    .iter()
                    .flat_map(|c| c.untracked.iter().cloned())
                    .collect();
                let oversized = self
                    .inner
                    .oversized
                    .lock()
                    .get(&repository.git_directory)
                    .cloned();
                let still_oversized: HashSet<String> = match &oversized {
                    Some(oversized) => {
                        let checks: Vec<_> = untracked
                            .iter()
                            .filter(|file| oversized.contains_key(*file))
                            .map(|file| async move {
                                let current = oversized_stamp(input, file).await;
                                (current.is_some() && current.as_ref() == oversized.get(file))
                                    .then(|| file.clone())
                            })
                            .collect();
                        futures::stream::iter(checks)
                            .buffered(8)
                            .filter_map(futures::future::ready)
                            .collect()
                            .await
                    }
                    None => HashSet::new(),
                };
                // Paths the source ignores are listed as untracked on every scan; they leave the index unchanged.
                let excluded = match (&scanned, &last) {
                    (Some(scanned), Some(last))
                        if &last.fingerprint == scanned
                            && changes.iter().all(|c| c.tracked.is_empty()) =>
                    {
                        Some(match &input.ignores {
                            Some(ignores) => {
                                let paths: Vec<String> = untracked
                                    .iter()
                                    .filter(|file| !still_oversized.contains(*file))
                                    .cloned()
                                    .collect();
                                self.ignored(ignores, &paths).await?
                            }
                            None => HashSet::new(),
                        })
                    }
                    _ => None,
                };
                if let (Some(last), Some(excluded)) = (&last, &excluded)
                    && untracked
                        .iter()
                        .all(|file| excluded.contains(file) || still_oversized.contains(file))
                {
                    return Ok(last.tree.clone());
                }
                let mut skipped = Vec::new();
                for change in &changes {
                    skipped.extend(
                        self.update_index(
                            repository,
                            change,
                            input.ignores.as_ref(),
                            input.maximum_untracked_file_bytes,
                            Some(&index),
                            excluded.as_ref(),
                        )
                        .await?,
                    );
                }
                let stamps: Vec<_> = skipped
                    .iter()
                    .map(|file| async move {
                        oversized_stamp(input, file)
                            .await
                            .map(|stamp| (file.clone(), stamp))
                    })
                    .collect();
                let stamps: HashMap<String, String> = futures::stream::iter(stamps)
                    .buffered(8)
                    .filter_map(futures::future::ready)
                    .collect()
                    .await;
                self.inner
                    .oversized
                    .lock()
                    .insert(repository.git_directory.clone(), stamps);
                self.write_tree_with(repository, Some(&index)).await
            })
            .await?;
        let mut last = self.inner.last_captures.lock();
        match installed {
            Some(fingerprint) => {
                last.insert(
                    repository.git_directory.clone(),
                    LastCapture {
                        fingerprint,
                        tree: tree.clone(),
                    },
                );
            }
            None => {
                last.remove(&repository.git_directory);
            }
        }
        Ok(tree)
    }

    /// `tree.capture`: record the scoped worktree state as a tree object. Callers queued behind a
    /// running capture share the next one, which starts after they all asked, so it still sees
    /// every change made before each call.
    pub async fn capture(&self, input: &CaptureInput) -> Result<TreeId, OperationError> {
        let key = serde_json::to_string(&(
            p(&input.repository.git_directory),
            p(&input.repository.worktree),
            &input.scopes,
            input
                .ignores
                .as_ref()
                .map(|ignores| p(&ignores.git_directory)),
            input.maximum_untracked_file_bytes,
        ))
        .unwrap_or_default();
        let pending = self
            .inner
            .pending_captures
            .lock()
            .get(&key)
            .map(|entry| entry.receiver.clone());
        if let Some(mut receiver) = pending
            && let Ok(value) = receiver.wait_for(Option::is_some).await
            && let Some(result) = value.clone()
        {
            return result;
        }
        // The leader was cancelled before it finished: run a capture of our own.
        let id = self
            .inner
            .pending_ids
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (sender, receiver) = tokio::sync::watch::channel(None);
        self.inner
            .pending_captures
            .lock()
            .insert(key.clone(), PendingCapture { id, receiver });
        let guard = PendingGuard {
            inner: self.inner.clone(),
            key,
            id,
        };
        let result = self.capture_locked(input, &guard).await;
        guard.release();
        let _ = sender.send(Some(result.clone()));
        result
    }

    async fn capture_locked(
        &self,
        input: &CaptureInput,
        pending: &PendingGuard,
    ) -> Result<TreeId, OperationError> {
        let lock = self.lock_for(&input.repository);
        let _held = lock.lock().await;
        pending.release();
        let first = self
            .inner
            .prepared_stores
            .lock()
            .insert(input.repository.git_directory.clone());
        if first {
            self.sweep_temporary_indexes(&input.repository).await;
            self.ensure_snapshot_config(&input.repository).await;
        }
        match self.attempt_capture(input).await {
            Ok(tree) => Ok(tree),
            Err(error) => {
                if !self.is_index_unreadable(&input.repository).await {
                    return Err(error);
                }
                tracing::warn!(
                    directory = %input.repository.git_directory.display(),
                    message = %error.message,
                    "rebuilding unreadable snapshot index"
                );
                self.rebuild_index(&input.repository, input.ignores.as_ref())
                    .await;
                self.attempt_capture(input).await
            }
        }
    }

    /// Only an index Git itself cannot read is rebuilt, decided by exit status.
    async fn is_index_unreadable(&self, repository: &Repository) -> bool {
        if !exists(&repository.git_directory.join("index")).await {
            return false;
        }
        match self
            .repository_operation(
                Operation::Refresh,
                repository,
                vec![
                    s("ls-files"),
                    s("-z"),
                    s("--"),
                    literal_pathspec(".opencode-probe"),
                ],
                RepoOptions::default(),
            )
            .await
        {
            Ok(_) => false,
            Err(error) => error.cause.is_none(),
        }
    }

    async fn rebuild_index(&self, repository: &Repository, source: Option<&Repository>) {
        self.inner
            .last_captures
            .lock()
            .remove(&repository.git_directory);
        let temporary = Self::temporary_index(repository);
        let _guard = TempGuard(temporary.clone());
        // The source's stat cache and cache-tree spare recovery from rehashing every tracked file.
        let copied = match source {
            Some(source) => self
                .seed_index(repository, source, &temporary)
                .await
                .is_ok(),
            None => false,
        };
        let index = repository.git_directory.join("index");
        if copied {
            let _ = tokio::fs::rename(&temporary, &index).await;
        } else {
            let _ = tokio::fs::remove_file(&index).await;
        }
    }

    /// Stores created by earlier releases would otherwise keep their original settings.
    async fn ensure_snapshot_config(&self, repository: &Repository) {
        let file = repository.git_directory.join(SNAPSHOT_CONFIG_FILE);
        let Ok(current) = tokio::fs::read_to_string(&file).await else {
            return;
        };
        if current == SNAPSHOT_CONFIG {
            return;
        }
        // Concurrent Git processes must never read a partially written file.
        let temporary = PathBuf::from(format!("{}.{}", file.display(), unique_suffix()));
        let _guard = TempGuard(temporary.clone());
        if tokio::fs::write(&temporary, SNAPSHOT_CONFIG).await.is_ok() {
            let _ = tokio::fs::rename(&temporary, &file).await;
        }
    }

    /// Temporary indexes left by killed processes; age comes from the creation time in the name.
    async fn sweep_temporary_indexes(&self, repository: &Repository) {
        let cutoff = now_ms().saturating_sub(HOUR_MS);
        let Ok(mut entries) = tokio::fs::read_dir(&repository.git_directory).await else {
            return;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(rest) = name.strip_prefix(TEMPORARY_INDEX_PREFIX) else {
                continue;
            };
            // `Number("")` is 0 and `Number("abc")` is NaN (never < cutoff).
            let first = rest.split('-').next().unwrap_or("");
            let created = if first.trim().is_empty() {
                Some(0u128)
            } else {
                first.trim().parse::<u128>().ok()
            };
            if created.is_some_and(|created| created < cutoff) {
                remove_file_force(&entry.path()).await;
            }
        }
    }
}
