//! Repository discovery, creation, remote/history queries and the sync commands used by the
//! repository cache.

use std::path::{Path, PathBuf};

use crate::paths::resolve_git_path;
use crate::process::{self, RunOptions, RunResult};

use super::support::{
    TempDirGuard, copy_index_async, execute, exists, failure_message, p, remove_file_force,
    repository_args, run, s, unique_suffix,
};
use super::{
    CheckoutInput, CloneInput, CommandError, FetchBranchInput, Git, OpOutput, Operation,
    OperationError, RepoOptions, Repository, SNAPSHOT_CONFIG, SNAPSHOT_CONFIG_FILE,
    SNAPSHOT_CONFIG_INCLUDE, fingerprint,
};

impl Git {
    // ---------------------------------------------------------------- repo

    /// `repo.discover`: nearest `.git` above `input`, then `rev-parse --git-dir --git-common-dir --show-toplevel`.
    pub async fn discover(&self, input: &Path) -> Option<Repository> {
        let mut current = input.to_path_buf();
        let dotgit = loop {
            let candidate = current.join(".git");
            if exists(&candidate).await {
                break candidate;
            }
            match current.parent() {
                Some(parent) if parent != current => current = parent.to_path_buf(),
                _ => return None,
            }
        };
        let cwd = dotgit.parent()?.to_path_buf();
        let result = run(
            &cwd,
            vec![
                s("rev-parse"),
                s("--git-dir"),
                s("--git-common-dir"),
                s("--show-toplevel"),
            ],
        )
        .await;
        let text = result.text();
        let lines: Vec<&str> = text
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .collect();
        let git_dir = lines.first().copied().unwrap_or("");
        let common_dir = lines.get(1).copied().unwrap_or("");
        let top_level = lines.get(2).copied().unwrap_or("");
        if git_dir.is_empty() || common_dir.is_empty() {
            return None;
        }
        Some(Repository {
            worktree: if top_level.is_empty() {
                cwd.clone()
            } else {
                resolve_git_path(&cwd, top_level)
            },
            git_directory: resolve_git_path(&cwd, git_dir),
            common_directory: resolve_git_path(&cwd, common_dir),
        })
    }

    async fn operation(
        &self,
        operation: Operation,
        directory: &Path,
        args: Vec<String>,
    ) -> Result<(), OperationError> {
        let result = execute(directory, args).await.map_err(|cause| {
            OperationError::caused(operation, directory, cause.to_string(), &cause)
        })?;
        if result.exit_code == 0 {
            return Ok(());
        }
        Err(OperationError::new(
            operation,
            Some(directory),
            failure_message(&result, operation),
        ))
    }

    /// `repo.clone`: `git clone --depth <depth=100> [--branch <b>] -- <remote> <dir>`.
    pub async fn clone_repository(&self, input: CloneInput) -> Result<Repository, OperationError> {
        let parent = input
            .directory
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("/"));
        let mut args = vec![
            s("clone"),
            s("--depth"),
            input.depth.unwrap_or(100).to_string(),
        ];
        if let Some(branch) = input.branch.as_deref().filter(|b| !b.is_empty()) {
            args.extend([s("--branch"), s(branch)]);
        }
        args.extend([s("--"), input.remote.clone(), p(&input.directory)]);
        self.operation(Operation::Clone, &parent, args).await?;
        match self.discover(&input.directory).await {
            Some(repository) => Ok(repository),
            None => Err(OperationError::new(
                Operation::Clone,
                Some(&input.directory),
                "Cloned repository could not be opened",
            )),
        }
    }

    /// `repo.create`: initialize a snapshot store. A new store is initialized in a temporary
    /// sibling directory and renamed into place.
    pub async fn create(
        &self,
        worktree: &Path,
        git_directory: &Path,
        seed: Option<&Repository>,
    ) -> Result<Repository, OperationError> {
        let repository = Repository {
            worktree: worktree.to_path_buf(),
            git_directory: git_directory.to_path_buf(),
            common_directory: git_directory.to_path_buf(),
        };
        if exists(&git_directory.join("HEAD")).await {
            self.init_repository(worktree, git_directory, git_directory, seed)
                .await?;
            return Ok(repository);
        }
        let temporary = PathBuf::from(format!(
            "{}.init-{}",
            git_directory.display(),
            unique_suffix()
        ));
        let _guard = TempDirGuard(temporary.clone());
        self.init_repository(worktree, git_directory, &temporary, seed)
            .await?;
        let renamed = tokio::fs::rename(&temporary, git_directory).await;
        if renamed.is_ok() || exists(&git_directory.join("HEAD")).await {
            return Ok(repository);
        }
        let cause = renamed.err().map(|e| e.to_string()).unwrap_or_default();
        Err(OperationError::caused(
            Operation::Create,
            git_directory,
            "Failed to move Git storage into place",
            cause,
        ))
    }

    async fn init_repository(
        &self,
        worktree: &Path,
        git_directory: &Path,
        directory: &Path,
        seed: Option<&Repository>,
    ) -> Result<(), OperationError> {
        let error = |message: &'static str| {
            move |cause: std::io::Error| {
                OperationError::caused(Operation::Create, git_directory, message, cause)
            }
        };
        tokio::fs::create_dir_all(directory)
            .await
            .map_err(error("Failed to create Git storage"))?;
        let temp = Repository {
            worktree: worktree.to_path_buf(),
            git_directory: directory.to_path_buf(),
            common_directory: directory.to_path_buf(),
        };
        self.repository_operation(
            Operation::Create,
            &temp,
            vec![s("init")],
            RepoOptions::default(),
        )
        .await?;
        async {
            tokio::fs::write(directory.join(SNAPSHOT_CONFIG_FILE), SNAPSHOT_CONFIG).await?;
            let config = directory.join("config");
            let current = tokio::fs::read_to_string(&config).await?;
            if current.contains(SNAPSHOT_CONFIG_INCLUDE) {
                return Ok(());
            }
            let addition = format!(
                "{}{}",
                if current.ends_with('\n') {
                    "\n"
                } else {
                    "\n\n"
                },
                SNAPSHOT_CONFIG_INCLUDE
            );
            use tokio::io::AsyncWriteExt;
            let mut file = tokio::fs::OpenOptions::new()
                .append(true)
                .open(&config)
                .await?;
            file.write_all(addition.as_bytes()).await?;
            file.flush().await
        }
        .await
        .map_err(error("Failed to configure Git storage"))?;
        let Some(seed) = seed else { return Ok(()) };
        let info = directory.join("objects").join("info");
        tokio::fs::create_dir_all(&info)
            .await
            .map_err(error("Failed to configure shared Git objects"))?;
        tokio::fs::write(
            info.join("alternates"),
            format!("{}\n", p(&seed.common_directory.join("objects"))),
        )
        .await
        .map_err(error("Failed to configure shared Git objects"))?;
        let index = directory.join("index");
        let store = Repository {
            worktree: worktree.to_path_buf(),
            git_directory: directory.to_path_buf(),
            common_directory: directory.to_path_buf(),
        };
        if self.seed_index(&store, seed, &index).await.is_err() {
            remove_file_force(&index).await;
        }
        Ok(())
    }

    /// Copy the source index into the store. A split index names a shared index file in its own
    /// Git directory, so those files are linked in just long enough to rewrite the copy as a
    /// complete index (`seedIndex`).
    pub(super) async fn seed_index(
        &self,
        store: &Repository,
        source: &Repository,
        target: &Path,
    ) -> Result<(), OperationError> {
        let failed = |message: &'static str| {
            move |cause: std::io::Error| {
                OperationError::caused(Operation::Refresh, &store.git_directory, message, cause)
            }
        };
        copy_index_async(&source.git_directory.join("index"), target)
            .await
            .map_err(failed("Failed to copy the source index"))?;
        let source_directory = source.git_directory.clone();
        let mut shared: Vec<String> = tokio::task::spawn_blocking(move || {
            std::fs::read_dir(&source_directory).map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .filter(|name| name.starts_with("sharedindex."))
                    .collect::<Vec<String>>()
            })
        })
        .await
        .map_err(std::io::Error::other)
        .and_then(|listed| listed)
        .map_err(failed("Failed to read the source Git directory"))?;
        if shared.is_empty() {
            return Ok(());
        }
        shared.sort();
        let result = async {
            for entry in &shared {
                let from = source.git_directory.join(entry);
                let to = store.git_directory.join(entry);
                if tokio::fs::hard_link(&from, &to).await.is_err() {
                    tokio::fs::copy(&from, &to)
                        .await
                        .map_err(failed("Failed to link the shared index"))?;
                }
            }
            self.repository_operation(
                Operation::Refresh,
                store,
                vec![s("update-index"), s("--no-split-index")],
                RepoOptions {
                    index: Some(target),
                    ..Default::default()
                },
            )
            .await
            .map(|_| ())
        }
        .await;
        for entry in &shared {
            remove_file_force(&store.git_directory.join(entry)).await;
        }
        result
    }

    // ---------------------------------------------------------------- remote / history

    /// `repo.fingerprint`: spawn-free stamp of the metadata that `discover`, `remote` and
    /// `root_commits` read for the `.git` entry at `dot_git`; `None` when it isn't a readable
    /// repository.
    pub async fn fingerprint(&self, dot_git: &Path) -> Option<String> {
        fingerprint(dot_git)
    }

    async fn command(&self, cwd: &Path, args: Vec<String>) -> Result<RunResult, CommandError> {
        execute(cwd, args.clone())
            .await
            .map_err(|cause| CommandError {
                args,
                exit_code: None,
                cause: Some(cause.to_string()),
            })
    }

    /// `remote.get`: `git remote get-url <name=origin>`. `Ok(None)` when the remote doesn't exist
    /// (exit 2); any other failure is a [`CommandError`].
    pub async fn remote(
        &self,
        repository: &Repository,
        name: Option<&str>,
    ) -> Result<Option<String>, CommandError> {
        let args = vec![s("remote"), s("get-url"), s(name.unwrap_or("origin"))];
        let result = self.command(&repository.worktree, args.clone()).await?;
        if result.exit_code == 2 {
            return Ok(None);
        }
        if result.exit_code != 0 {
            return Err(CommandError {
                args,
                exit_code: Some(result.exit_code),
                cause: None,
            });
        }
        Ok(Some(result.text().trim().to_string()).filter(|v| !v.is_empty()))
    }

    /// `history.rootCommits`: `git rev-list --max-parents=0 HEAD`, sorted; empty when HEAD is unborn.
    pub async fn root_commits(&self, repository: &Repository) -> Result<Vec<String>, CommandError> {
        let args = vec![s("rev-list"), s("--max-parents=0"), s("HEAD")];
        let result = self.command(&repository.worktree, args.clone()).await?;
        if result.exit_code == 0 {
            let mut out: Vec<String> = result
                .text()
                .split('\n')
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect();
            out.sort();
            return Ok(out);
        }
        // `rev-parse -q --verify` exits 1 only when HEAD doesn't resolve, i.e. it is unborn.
        let verify = self
            .command(
                &repository.worktree,
                vec![s("rev-parse"), s("-q"), s("--verify"), s("HEAD")],
            )
            .await?;
        if verify.exit_code == 1 {
            return Ok(Vec::new());
        }
        Err(CommandError {
            args,
            exit_code: Some(result.exit_code),
            cause: None,
        })
    }

    /// `history.head`: `git rev-parse HEAD`.
    pub async fn head(&self, repository: &Repository) -> Option<String> {
        let result = run(&repository.worktree, vec![s("rev-parse"), s("HEAD")]).await;
        if result.exit_code != 0 {
            return None;
        }
        Some(result.text().trim().to_string()).filter(|v| !v.is_empty())
    }

    /// `history.branch`: `git symbolic-ref --quiet --short HEAD`.
    pub async fn branch(&self, repository: &Repository) -> Option<String> {
        let result = run(
            &repository.worktree,
            vec![s("symbolic-ref"), s("--quiet"), s("--short"), s("HEAD")],
        )
        .await;
        if result.exit_code != 0 {
            return None;
        }
        Some(result.text().trim().to_string()).filter(|v| !v.is_empty())
    }

    /// `history.defaultRemoteBranch`: `git symbolic-ref refs/remotes/<remote>/HEAD`.
    pub async fn default_remote_branch(
        &self,
        repository: &Repository,
        remote: Option<&str>,
    ) -> Option<String> {
        let remote = remote.unwrap_or("origin");
        let result = run(
            &repository.worktree,
            vec![s("symbolic-ref"), format!("refs/remotes/{remote}/HEAD")],
        )
        .await;
        if result.exit_code != 0 {
            return None;
        }
        let text = result.text();
        let trimmed = text.trim();
        let prefix = format!("refs/remotes/{remote}/");
        let value = trimmed.strip_prefix(&prefix).unwrap_or(trimmed);
        Some(value.to_string()).filter(|v| !v.is_empty())
    }

    // ---------------------------------------------------------------- sync

    /// `sync.fetchRemotes`: `git fetch --all [--prune]`.
    pub async fn fetch_remotes(
        &self,
        repository: &Repository,
        prune: Option<bool>,
    ) -> Result<(), OperationError> {
        let mut args = vec![s("fetch"), s("--all")];
        if prune != Some(false) {
            args.push(s("--prune"));
        }
        self.operation(Operation::Fetch, &repository.worktree, args)
            .await
    }

    /// `sync.fetchBranch`: `git fetch <remote> [+]refs/heads/<b>:refs/remotes/<remote>/<b>`.
    pub async fn fetch_branch(
        &self,
        repository: &Repository,
        input: FetchBranchInput,
    ) -> Result<(), OperationError> {
        let remote = input.remote.unwrap_or_else(|| s("origin"));
        let spec = format!(
            "refs/heads/{}:refs/remotes/{}/{}",
            input.branch, remote, input.branch
        );
        let spec = if input.force == Some(false) {
            spec
        } else {
            format!("+{spec}")
        };
        self.operation(
            Operation::Fetch,
            &repository.worktree,
            vec![s("fetch"), remote, spec],
        )
        .await
    }

    /// `sync.checkoutRemoteBranch`: `git checkout -B <b> <remote>/<b>` (or `git checkout <b>`).
    pub async fn checkout_remote_branch(
        &self,
        repository: &Repository,
        input: CheckoutInput,
    ) -> Result<(), OperationError> {
        let remote = input.remote.unwrap_or_else(|| s("origin"));
        let mut args = vec![s("checkout")];
        if input.reset == Some(false) {
            args.push(input.branch);
        } else {
            args.extend([
                s("-B"),
                input.branch.clone(),
                format!("{remote}/{}", input.branch),
            ]);
        }
        self.operation(Operation::Checkout, &repository.worktree, args)
            .await
    }

    /// `sync.resetHard`: `git reset --hard <revision>`.
    pub async fn reset_hard(
        &self,
        repository: &Repository,
        revision: &str,
    ) -> Result<(), OperationError> {
        self.operation(
            Operation::Reset,
            &repository.worktree,
            vec![s("reset"), s("--hard"), s(revision)],
        )
        .await
    }

    // ---------------------------------------------------------------- repository-scoped commands

    pub(super) async fn repository_operation(
        &self,
        operation: Operation,
        repository: &Repository,
        args: Vec<String>,
        options: RepoOptions<'_>,
    ) -> Result<OpOutput, OperationError> {
        let mut env = Vec::new();
        if let Some(index) = options.index {
            env.push(("GIT_INDEX_FILE", p(index)));
        }
        let result = process::run(
            &repository.worktree,
            &repository_args(repository, args),
            RunOptions {
                env,
                stdin: options.stdin,
                max_output_bytes: options.max_output_bytes,
            },
        )
        .await
        .map_err(|cause| {
            OperationError::caused(operation, &repository.worktree, cause.to_string(), &cause)
        })?;
        if result.exit_code == 0 {
            return Ok(OpOutput {
                text: result.text(),
                truncated: result.stdout_truncated,
            });
        }
        Err(OperationError::new(
            operation,
            Some(&repository.worktree),
            failure_message(&result, operation),
        ))
    }
}
