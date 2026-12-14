//! Linked worktree commands: create, remove and list.

use std::path::Path;

use crate::paths::resolve_git_path;

use super::support::{FORCE_REQUIRED, execute, p, s};
use super::{Git, Repository, Worktree, WorktreeError, WorktreeKind, WorktreeOperation};

impl Git {
    // ---------------------------------------------------------------- worktrees

    async fn worktree_run(
        &self,
        operation: WorktreeOperation,
        args: Vec<String>,
        directory: Option<&Path>,
        cwd: &Path,
    ) -> Result<String, WorktreeError> {
        let result = execute(cwd, args).await.map_err(|cause| WorktreeError {
            operation,
            message: cause.to_string(),
            directory: directory.map(Path::to_path_buf),
            force_required: None,
            cause: Some(cause.to_string()),
        })?;
        if result.exit_code == 0 {
            return Ok(result.text());
        }
        let stderr = result.stderr_text();
        let stdout = result.text();
        let message = [stderr.trim(), stdout.trim()]
            .into_iter()
            .find(|v| !v.is_empty())
            .unwrap_or("Git failed")
            .to_string();
        Err(WorktreeError {
            operation,
            force_required: Some(
                operation == WorktreeOperation::Remove && FORCE_REQUIRED.is_match(&message),
            ),
            message,
            directory: directory.map(Path::to_path_buf),
            cause: None,
        })
    }

    /// `worktree.create`: `git worktree add --detach -- <dir> <ref or HEAD>`.
    pub async fn worktree_create(
        &self,
        repository: &Repository,
        directory: &Path,
        reference: Option<&str>,
    ) -> Result<Repository, WorktreeError> {
        self.worktree_run(
            WorktreeOperation::Create,
            vec![
                s("worktree"),
                s("add"),
                s("--detach"),
                s("--"),
                p(directory),
                s(reference.unwrap_or("HEAD")),
            ],
            Some(directory),
            &repository.worktree,
        )
        .await?;
        match self.discover(directory).await {
            Some(repository) => Ok(repository),
            None => Err(WorktreeError {
                operation: WorktreeOperation::Create,
                message: s("Created worktree could not be opened"),
                directory: Some(directory.to_path_buf()),
                force_required: None,
                cause: None,
            }),
        }
    }

    /// `worktree.remove`: `git worktree remove [--force] <dir>`, run from the common directory.
    pub async fn worktree_remove(
        &self,
        repository: &Repository,
        directory: &Path,
        force: bool,
    ) -> Result<(), WorktreeError> {
        let mut args = vec![s("worktree"), s("remove")];
        if force {
            args.push(s("--force"));
        }
        args.push(p(directory));
        self.worktree_run(
            WorktreeOperation::Remove,
            args,
            Some(directory),
            &repository.common_directory,
        )
        .await?;
        Ok(())
    }

    /// `worktree.list`: `git worktree list --porcelain`; the first entry is `main`.
    pub async fn worktree_list(
        &self,
        repository: &Repository,
    ) -> Result<Vec<Worktree>, WorktreeError> {
        let text = self
            .worktree_run(
                WorktreeOperation::List,
                vec![s("worktree"), s("list"), s("--porcelain")],
                None,
                &repository.worktree,
            )
            .await?;
        Ok(text
            .split('\n')
            .filter(|line| line.starts_with("worktree "))
            .enumerate()
            .map(|(index, line)| Worktree {
                directory: resolve_git_path(&repository.worktree, line["worktree ".len()..].trim()),
                kind: if index == 0 {
                    WorktreeKind::Main
                } else {
                    WorktreeKind::Linked
                },
            })
            .collect())
    }
}
