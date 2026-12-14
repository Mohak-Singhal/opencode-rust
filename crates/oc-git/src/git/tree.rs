//! Tree queries and restore: listing tree files, diffing two trees, and restoring paths from a tree.

use std::collections::{HashMap, HashSet};

use futures::StreamExt;
use oc_schema::types::{FileDiff, FileStatus};

use crate::patch::{self, Patch};

use super::support::{
    TREE_ENTRY, TREE_ENTRY_PREFIX, js_len, js_number, literal_pathspec, nuls, remove_recursive, s,
};
use super::{
    ARGUMENT_BUDGET, DiffInput, Git, OpOutput, Operation, OperationError, RepoOptions, Repository,
    TreeId, can_batch_restore, path_groups,
};

impl Git {
    // ---------------------------------------------------------------- trees

    /// `tree.files`: both sides of renames (`--no-renames`).
    pub async fn tree_files(
        &self,
        repository: &Repository,
        from: &TreeId,
        to: &TreeId,
    ) -> Result<Vec<String>, OperationError> {
        let output = self
            .repository_operation(
                Operation::ListFiles,
                repository,
                vec![
                    s("diff"),
                    s("--name-only"),
                    s("--no-renames"),
                    s("-z"),
                    from.0.clone(),
                    to.0.clone(),
                ],
                RepoOptions::default(),
            )
            .await?;
        Ok(nuls(&output.text))
    }

    /// `tree.diff`: structured per-file diffs with a 10 MB total patch budget.
    pub async fn tree_diff(
        &self,
        repository: &Repository,
        input: &DiffInput,
    ) -> Result<Vec<FileDiff>, OperationError> {
        if input.paths.as_ref().is_some_and(|paths| paths.is_empty()) {
            return Ok(Vec::new());
        }
        let groups: Vec<Option<Vec<String>>> = match &input.paths {
            Some(paths) => path_groups(paths).into_iter().map(Some).collect(),
            None => vec![None],
        };
        let mut diffs = Vec::new();
        let mut budget = patch::MAX_TOTAL_PATCH_BYTES as i64;
        for paths in groups {
            let (group, bytes, truncated) = self
                .diff_group(repository, input, paths.as_deref(), budget)
                .await?;
            diffs.extend(group);
            budget = if truncated { 0 } else { budget - bytes as i64 };
        }
        Ok(diffs)
    }

    async fn diff_group(
        &self,
        repository: &Repository,
        input: &DiffInput,
        paths: Option<&[String]>,
        budget: i64,
    ) -> Result<(Vec<FileDiff>, usize, bool), OperationError> {
        let mut args = vec![
            s("--no-renames"),
            input.from.0.clone(),
            input.to.0.clone(),
            s("--"),
        ];
        args.extend(paths.unwrap_or(&[]).iter().cloned());
        let with = |prefix: &[&str]| -> Vec<String> {
            prefix
                .iter()
                .map(|v| s(v))
                .chain(args.iter().cloned())
                .collect()
        };
        let names = self.repository_operation(
            Operation::Diff,
            repository,
            with(&["--literal-pathspecs", "diff", "--name-status", "-z"]),
            RepoOptions::default(),
        );
        let numbers = self.repository_operation(
            Operation::Diff,
            repository,
            with(&["--literal-pathspecs", "diff", "--numstat", "-z"]),
            RepoOptions::default(),
        );
        let unified = format!("--unified={}", input.context.unwrap_or(3));
        let patch_args = with(&[
            "--literal-pathspecs",
            "-c",
            "core.quotepath=false",
            "diff",
            "--no-ext-diff",
            &unified,
        ]);
        // Patch headers have no -z form: unquoted paths keep chunks matching non-ASCII names.
        let patch_future = async {
            if budget > 0 {
                self.repository_operation(
                    Operation::Diff,
                    repository,
                    patch_args,
                    RepoOptions {
                        max_output_bytes: Some(budget as usize),
                        ..Default::default()
                    },
                )
                .await
            } else {
                Ok(OpOutput {
                    text: String::new(),
                    truncated: true,
                })
            }
        };
        let (names, numbers, patch_output) = tokio::try_join!(names, numbers, patch_future)?;
        let statuses = nuls(&names.text);
        let mut files: Vec<(String, FileStatus)> = Vec::new();
        for (index, code) in statuses.iter().enumerate() {
            if index % 2 != 0 {
                continue;
            }
            let Some(file) = statuses.get(index + 1) else {
                continue;
            };
            let status = if code.starts_with('A') {
                FileStatus::Added
            } else if code.starts_with('D') {
                FileStatus::Deleted
            } else {
                FileStatus::Modified
            };
            files.push((file.clone(), status));
        }
        let mut stats: HashMap<String, (bool, u64, u64)> = HashMap::new();
        for line in nuls(&numbers.text) {
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() < 3 || parts[0].is_empty() || parts[1].is_empty() {
                continue;
            }
            let file = parts[2..].join("\t");
            let value = if parts[0] == "-" || parts[1] == "-" {
                (true, 0, 0)
            } else {
                (false, js_number(parts[0]), js_number(parts[1]))
            };
            stats.insert(file, value);
        }
        let patch = Patch {
            text: patch_output.text,
            truncated: patch_output.truncated,
        };
        let patches = patch::chunks_by_file(&patch, |index| files.get(index).map(|f| f.0.clone()));
        let diffs = files
            .into_iter()
            .map(|(file, status)| {
                let stat = stats.get(&file);
                let patch_text = if stat.is_some_and(|s| s.0) {
                    String::new()
                } else {
                    patches
                        .get(&file)
                        .cloned()
                        .unwrap_or_else(|| patch::empty_patch(&file))
                };
                FileDiff {
                    additions: stat.map(|s| s.1).unwrap_or(0),
                    deletions: stat.map(|s| s.2).unwrap_or(0),
                    patch: patch_text,
                    status,
                    file,
                    more: None,
                }
            })
            .collect();
        Ok((diffs, patch.text.len(), patch.truncated))
    }

    async fn has_entry(
        &self,
        repository: &Repository,
        tree: &TreeId,
        file: &str,
    ) -> Result<bool, OperationError> {
        let output = self
            .repository_operation(
                Operation::Restore,
                repository,
                vec![
                    s("ls-tree"),
                    s("-z"),
                    tree.0.clone(),
                    s("--"),
                    literal_pathspec(file),
                ],
                RepoOptions::default(),
            )
            .await?;
        let text = output.text.strip_suffix('\0').unwrap_or(&output.text);
        if text.is_empty() {
            return Ok(false);
        }
        if !TREE_ENTRY_PREFIX.is_match(text) {
            return Err(OperationError::new(
                Operation::Restore,
                Some(&repository.worktree),
                format!("Invalid tree entry for {file}"),
            ));
        }
        Ok(true)
    }

    async fn remove_path(&self, repository: &Repository, file: &str) -> Result<(), OperationError> {
        remove_recursive(&repository.worktree.join(file))
            .await
            .map_err(|cause| {
                OperationError::caused(
                    Operation::Restore,
                    &repository.worktree,
                    format!("Failed to remove {file}"),
                    cause,
                )
            })
    }

    async fn paths_in_tree(
        &self,
        repository: &Repository,
        tree: &TreeId,
        files: &[String],
    ) -> Result<HashSet<String>, OperationError> {
        let pathspecs: Vec<String> = files.iter().map(|f| literal_pathspec(f)).collect();
        let fits = pathspecs.iter().map(|p| js_len(p) + 1).sum::<usize>() <= ARGUMENT_BUDGET;
        let args = if fits {
            let mut args = vec![s("ls-tree"), s("-z"), tree.0.clone(), s("--")];
            args.extend(pathspecs);
            args
        } else {
            vec![
                s("ls-tree"),
                s("-r"),
                s("-t"),
                s("-z"),
                s("--full-tree"),
                tree.0.clone(),
            ]
        };
        let output = self
            .repository_operation(Operation::Restore, repository, args, RepoOptions::default())
            .await?;
        let mut listed = HashSet::new();
        for record in nuls(&output.text) {
            match TREE_ENTRY.captures(&record) {
                Some(captures) => {
                    listed.insert(captures[1].to_string());
                }
                None => {
                    return Err(OperationError::new(
                        Operation::Restore,
                        Some(&repository.worktree),
                        format!("Invalid tree entry: {record}"),
                    ));
                }
            }
        }
        Ok(listed)
    }

    /// `tree.restore`: restore each path from its tree; paths absent from the tree are deleted.
    /// `files` keeps insertion order like a JS `Map`.
    pub async fn restore(
        &self,
        repository: &Repository,
        files: &[(String, TreeId)],
    ) -> Result<(), OperationError> {
        let lock = self.lock_for(repository);
        let _held = lock.lock().await;
        if files.is_empty() {
            return Ok(());
        }
        let keys: Vec<String> = files.iter().map(|(file, _)| file.clone()).collect();
        if !can_batch_restore(&keys) {
            for (file, tree) in files {
                if !self.has_entry(repository, tree, file).await? {
                    self.remove_path(repository, file).await?;
                    continue;
                }
                self.with_temporary_index(repository, |index| async move {
                    self.repository_operation(
                        Operation::Restore,
                        repository,
                        vec![
                            s("checkout"),
                            tree.0.clone(),
                            s("--"),
                            literal_pathspec(file),
                        ],
                        RepoOptions {
                            index: Some(&index),
                            ..Default::default()
                        },
                    )
                    .await
                    .map(|_| ())
                })
                .await?;
            }
            return Ok(());
        }
        let mut groups: Vec<(TreeId, Vec<String>)> = Vec::new();
        for (file, tree) in files {
            match groups.iter_mut().find(|(t, _)| t == tree) {
                Some((_, list)) => list.push(file.clone()),
                None => groups.push((tree.clone(), vec![file.clone()])),
            }
        }
        let mut plan: Vec<(TreeId, Vec<String>, Vec<String>)> = Vec::new();
        for (tree, files) in groups {
            let present = self.paths_in_tree(repository, &tree, &files).await?;
            let (inside, absent): (Vec<String>, Vec<String>) =
                files.into_iter().partition(|f| present.contains(f));
            plan.push((tree, inside, absent));
        }
        // Checkouts go first, so one failing removal cannot stop the other files from being restored.
        let checkouts: Vec<&(TreeId, Vec<String>, Vec<String>)> =
            plan.iter().filter(|item| !item.1.is_empty()).collect();
        if !checkouts.is_empty() {
            self.with_temporary_index(repository, |index| async move {
                for (tree, present, _) in checkouts {
                    let stdin = present
                        .iter()
                        .map(|f| literal_pathspec(f))
                        .collect::<Vec<_>>()
                        .join("\0")
                        + "\0";
                    self.repository_operation(
                        Operation::Restore,
                        repository,
                        vec![
                            s("checkout"),
                            tree.0.clone(),
                            s("--pathspec-from-file=-"),
                            s("--pathspec-file-nul"),
                        ],
                        RepoOptions {
                            stdin: Some(stdin.into_bytes()),
                            index: Some(&index),
                            ..Default::default()
                        },
                    )
                    .await?;
                }
                Ok(())
            })
            .await?;
        }
        let absent: Vec<&String> = plan.iter().flat_map(|item| item.2.iter()).collect();
        let removals: Vec<_> = absent
            .into_iter()
            .map(|file| self.remove_path(repository, file))
            .collect();
        let results: Vec<Result<(), OperationError>> =
            futures::stream::iter(removals).buffered(16).collect().await;
        results.into_iter().collect()
    }
}
