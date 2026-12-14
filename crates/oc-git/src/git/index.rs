//! Snapshot index maintenance: change listing, index updates, refresh, ignore checks and tree writes
//! through temporary indexes.

use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::StreamExt;

use crate::process::{self, RunOptions};

use super::support::{
    TREE_ID, TempGuard, copy_index_async, embedded_repository, exists, index_fingerprint,
    literal_pathspec, now_ms, nuls, oversized, p, repository_args, retry_concurrent_object_write,
    s, unique_suffix,
};
use super::{
    Changes, Git, Operation, OperationError, RefreshResult, RepoOptions, Repository,
    TEMPORARY_INDEX_PREFIX, TreeId,
};

impl Git {
    /// Both commands only read the index, so they never take `index.lock`.
    pub(super) async fn list_changes(
        &self,
        repository: &Repository,
        scope: &str,
        index: Option<&Path>,
        exclude_from: Option<&Path>,
    ) -> Result<Changes, OperationError> {
        let mut others = vec![s("ls-files"), s("--others")];
        if let Some(exclude_from) = exclude_from {
            others.push(format!("--exclude-from={}", p(exclude_from)));
        }
        others.extend([
            s("--exclude-standard"),
            s("-z"),
            s("--"),
            literal_pathspec(scope),
        ]);
        let (tracked, untracked) = tokio::try_join!(
            self.list_paths(
                repository,
                vec![
                    s("diff-files"),
                    s("--name-only"),
                    s("-z"),
                    s("--"),
                    literal_pathspec(scope)
                ],
                index
            ),
            self.list_paths(repository, others, index),
        )?;
        Ok(Changes { tracked, untracked })
    }

    async fn list_paths(
        &self,
        repository: &Repository,
        args: Vec<String>,
        index: Option<&Path>,
    ) -> Result<Vec<String>, OperationError> {
        let output = self
            .repository_operation(
                Operation::Refresh,
                repository,
                args,
                RepoOptions {
                    index,
                    ..Default::default()
                },
            )
            .await?;
        // Embedded repositories are listed as `dir/`; update-index records them as gitlinks.
        Ok(nuls(&output.text)
            .into_iter()
            .map(|file| file.strip_suffix('/').map(str::to_string).unwrap_or(file))
            .collect())
    }

    pub(super) async fn update_index(
        &self,
        repository: &Repository,
        changes: &Changes,
        ignores: Option<&Repository>,
        maximum_untracked_file_bytes: Option<u64>,
        index: Option<&Path>,
        excluded: Option<&HashSet<String>>,
    ) -> Result<Vec<String>, OperationError> {
        let candidates: Vec<String> = changes
            .tracked
            .iter()
            .chain(changes.untracked.iter())
            .cloned()
            .collect();
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let computed;
        let excluded = match excluded {
            Some(excluded) => excluded,
            None => {
                computed = match ignores {
                    Some(ignores) => self.ignored(ignores, &candidates).await?,
                    None => HashSet::new(),
                };
                &computed
            }
        };
        let skipped: Vec<String> = match maximum_untracked_file_bytes.filter(|max| *max > 0) {
            Some(maximum) => {
                let checks: Vec<_> = changes
                    .untracked
                    .iter()
                    .filter(|item| !excluded.contains(*item))
                    .map(|item| oversized(repository.worktree.join(item), item.clone(), maximum))
                    .collect();
                futures::stream::iter(checks)
                    .buffered(8)
                    .filter_map(futures::future::ready)
                    .collect()
                    .await
            }
            None => Vec::new(),
        };
        let skip: HashSet<&String> = skipped.iter().collect();
        let added: Vec<&String> = candidates
            .iter()
            .filter(|item| !excluded.contains(*item) && !skip.contains(item))
            .collect();
        // Untracked paths are not in the index, so only tracked paths that are now ignored need removing.
        let removed: Vec<&String> = changes
            .tracked
            .iter()
            .filter(|item| excluded.contains(*item))
            .collect();
        if !removed.is_empty() {
            let stdin = removed
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join("\0")
                + "\0";
            self.repository_operation(
                Operation::Refresh,
                repository,
                vec![
                    s("update-index"),
                    s("--force-remove"),
                    s("-z"),
                    s("--stdin"),
                ],
                RepoOptions {
                    stdin: Some(stdin.into_bytes()),
                    index,
                    ..Default::default()
                },
            )
            .await?;
        }
        // update-index drops a tracked file replaced by an embedded repository; a second line for the
        // same path, in the same call, records its gitlink.
        let checks: Vec<_> = changes
            .tracked
            .iter()
            .filter(|item| !excluded.contains(*item))
            .map(|item| {
                embedded_repository(repository.worktree.join(item).join(".git"), item.clone())
            })
            .collect();
        let embedded: Vec<String> = futures::stream::iter(checks)
            .buffered(8)
            .filter_map(futures::future::ready)
            .collect()
            .await;
        if !added.is_empty() {
            let stdin = added
                .iter()
                .map(|s| s.as_str())
                .chain(embedded.iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join("\0")
                + "\0";
            retry_concurrent_object_write(cfg!(windows), || {
                self.repository_operation(
                    Operation::Refresh,
                    repository,
                    vec![
                        s("update-index"),
                        s("--add"),
                        s("--remove"),
                        s("--replace"),
                        s("-z"),
                        s("--stdin"),
                    ],
                    RepoOptions {
                        stdin: Some(stdin.clone().into_bytes()),
                        index,
                        ..Default::default()
                    },
                )
            })
            .await?;
        }
        Ok(skipped)
    }

    /// `index.refresh`: refresh only the requested project-relative scope, preserving all other entries.
    pub async fn refresh(
        &self,
        repository: &Repository,
        scope: &str,
        ignores: Option<&Repository>,
        maximum_untracked_file_bytes: Option<u64>,
    ) -> Result<RefreshResult, OperationError> {
        let changes = self.list_changes(repository, scope, None, None).await?;
        let skipped = self
            .update_index(
                repository,
                &changes,
                ignores,
                maximum_untracked_file_bytes,
                None,
                None,
            )
            .await?;
        Ok(RefreshResult { skipped })
    }

    /// `index.ignored`: `check-ignore --no-index --stdin -z` (exit 0 or 1 both succeed).
    pub async fn ignored(
        &self,
        repository: &Repository,
        paths: &[String],
    ) -> Result<HashSet<String>, OperationError> {
        if paths.is_empty() {
            return Ok(HashSet::new());
        }
        let stdin = paths.join("\0") + "\0";
        let result = process::run(
            &repository.worktree,
            &repository_args(
                repository,
                vec![s("check-ignore"), s("--no-index"), s("--stdin"), s("-z")],
            ),
            RunOptions {
                stdin: Some(stdin.into_bytes()),
                ..Default::default()
            },
        )
        .await
        .map_err(|cause| {
            OperationError::caused(
                Operation::ListFiles,
                &repository.worktree,
                cause.to_string(),
                &cause,
            )
        })?;
        if result.exit_code != 0 && result.exit_code != 1 {
            let stderr = result.stderr_text();
            let stderr = stderr.trim();
            return Err(OperationError::new(
                Operation::ListFiles,
                Some(&repository.worktree),
                if stderr.is_empty() {
                    "Failed to check ignored paths"
                } else {
                    stderr
                },
            ));
        }
        Ok(nuls(&result.text()).into_iter().collect())
    }

    pub(super) async fn write_tree_with(
        &self,
        repository: &Repository,
        index: Option<&Path>,
    ) -> Result<TreeId, OperationError> {
        let output = retry_concurrent_object_write(cfg!(windows), || {
            self.repository_operation(
                Operation::WriteTree,
                repository,
                vec![s("write-tree")],
                RepoOptions {
                    index,
                    ..Default::default()
                },
            )
        })
        .await?;
        let tree = output.text.trim().to_string();
        if TREE_ID.is_match(&tree) {
            return Ok(TreeId(tree));
        }
        Err(OperationError::new(
            Operation::WriteTree,
            Some(&repository.worktree),
            format!("Invalid tree ID: {tree}"),
        ))
    }

    /// `tree.write`: `write-tree` against the store's own index.
    pub async fn write_tree(&self, repository: &Repository) -> Result<TreeId, OperationError> {
        self.write_tree_with(repository, None).await
    }

    pub(super) fn temporary_index(repository: &Repository) -> PathBuf {
        repository.git_directory.join(format!(
            "{TEMPORARY_INDEX_PREFIX}{}-{}",
            now_ms(),
            unique_suffix()
        ))
    }

    /// Run index writes against a temporary index, then rename it over the store's index.
    /// Returns the value and, when the rename succeeded, the fingerprint of the installed index.
    pub(super) async fn with_temporary_index<T, F, Fut>(
        &self,
        repository: &Repository,
        use_index: F,
    ) -> Result<(T, Option<String>), OperationError>
    where
        F: FnOnce(PathBuf) -> Fut,
        Fut: Future<Output = Result<T, OperationError>>,
    {
        let current = repository.git_directory.join("index");
        let index = Self::temporary_index(repository);
        let _guard = TempGuard(index.clone());
        if exists(&current).await && tokio::fs::hard_link(&current, &index).await.is_err() {
            copy_index_async(&current, &index).await.map_err(|cause| {
                OperationError::caused(
                    Operation::Refresh,
                    &repository.git_directory,
                    "Failed to prepare a temporary index",
                    cause,
                )
            })?;
        }
        let value = use_index(index.clone()).await?;
        // Fingerprint before the rename, so a concurrent writer's index can never be paired with this tree.
        let fingerprint = index_fingerprint(&index);
        let mut renamed = false;
        for attempt in 0..4 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            if tokio::fs::rename(&index, &current).await.is_ok() {
                renamed = true;
                break;
            }
        }
        Ok((value, if renamed { fingerprint } else { None }))
    }
}
