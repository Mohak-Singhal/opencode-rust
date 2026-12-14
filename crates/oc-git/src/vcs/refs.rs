//! Branch and reference queries: current/default branch, branch listing, ref resolution and the
//! review base.

use super::runner::{FULL_REF, HEX_COMMIT, NAMED_REF_REJECT, REFLOG, REMOTE_PREFIX, sv};
use super::{Base, BaseSource, BranchOptions, DefaultBranch, DiffError, GitVcs};

impl GitVcs {
    /// `git symbolic-ref --quiet --short HEAD`
    pub async fn current_branch(&self) -> Option<String> {
        let result = self
            .runner()
            .run(
                sv(&["symbolic-ref", "--quiet", "--short", "HEAD"]),
                &self.directory,
                None,
            )
            .await;
        if result.exit_code != 0 {
            return None;
        }
        Some(result.text.trim().to_string()).filter(|v| !v.is_empty())
    }

    /// `for-each-ref` over heads and remotes, newest commit first; `*/HEAD` refs dropped.
    /// `refname:short` collapses `refs/remotes/<remote>/HEAD` to the bare remote name, so the
    /// namespace is stripped instead. Search and limit apply here because ref globs cannot cross
    /// `/` and `--count` precedes the filter.
    pub async fn branches(&self, options: &BranchOptions) -> Vec<String> {
        let search = options
            .search
            .as_deref()
            .map(|s| s.trim().to_lowercase())
            .unwrap_or_default();
        let args = sv(&[
            "for-each-ref",
            "--sort=refname",
            "--sort=-committerdate",
            "--format=%(refname:lstrip=2)",
            "refs/heads",
            "refs/remotes",
        ]);
        let items = self
            .runner()
            .lines(args, &self.directory)
            .await
            .into_iter()
            .filter(|item| {
                !item.ends_with("/HEAD")
                    && (search.is_empty() || item.to_lowercase().contains(&search))
            });
        match options.limit {
            Some(limit) => items.take(limit as usize).collect(),
            None => items.collect(),
        }
    }

    async fn primary_remote(&self) -> Option<String> {
        let list = self.runner().lines(sv(&["remote"]), &self.directory).await;
        if list.iter().any(|r| r == "origin") {
            return Some("origin".to_string());
        }
        if list.len() == 1 {
            return list.into_iter().next();
        }
        if list.iter().any(|r| r == "upstream") {
            return Some("upstream".to_string());
        }
        list.into_iter().next()
    }

    /// Remote HEAD of the primary remote, else `init.defaultBranch`, `main` or `master` when present.
    pub async fn default_branch(&self) -> Option<DefaultBranch> {
        let runner = self.runner();
        let cwd = &self.directory;
        if let Some(remote) = self.primary_remote().await {
            let head = runner
                .run(
                    vec!["symbolic-ref".into(), format!("refs/remotes/{remote}/HEAD")],
                    cwd,
                    None,
                )
                .await;
            if head.exit_code == 0 {
                let trimmed = head.text.trim();
                let reference = trimmed
                    .strip_prefix("refs/remotes/")
                    .unwrap_or(trimmed)
                    .to_string();
                let name = reference
                    .strip_prefix(&format!("{remote}/"))
                    .unwrap_or("")
                    .to_string();
                if !name.is_empty() {
                    return Some(DefaultBranch { name, reference });
                }
            }
        }
        let list = runner
            .lines(
                sv(&["for-each-ref", "--format=%(refname:lstrip=2)", "refs/heads"]),
                cwd,
            )
            .await;
        let configured = runner
            .run(sv(&["config", "init.defaultBranch"]), cwd, None)
            .await;
        let name = configured.text.trim();
        if !name.is_empty() && list.iter().any(|b| b == name) {
            return Some(DefaultBranch {
                name: name.to_string(),
                reference: name.to_string(),
            });
        }
        for candidate in ["main", "master"] {
            if list.iter().any(|b| b == candidate) {
                return Some(DefaultBranch {
                    name: candidate.to_string(),
                    reference: candidate.to_string(),
                });
            }
        }
        None
    }

    async fn resolve(&self, reference: &str) -> Option<String> {
        let result = self
            .runner()
            .run(
                vec![
                    "rev-parse".into(),
                    "--verify".into(),
                    "--end-of-options".into(),
                    format!("{reference}^{{commit}}"),
                ],
                &self.directory,
                None,
            )
            .await;
        if result.exit_code != 0 {
            return None;
        }
        Some(result.text.trim().to_string()).filter(|v| !v.is_empty())
    }

    async fn ancestor(&self, commit: &str, reference: &str) -> bool {
        if !HEX_COMMIT.is_match(commit) {
            return false;
        }
        self.runner()
            .run(
                sv(&["merge-base", "--is-ancestor", commit, reference]),
                &self.directory,
                None,
            )
            .await
            .exit_code
            == 0
    }

    /// Creation hints must identify a branch, not HEAD, an object ID, or a revision expression.
    async fn named_ref(&self, input: &str) -> Option<(String, String)> {
        if input == "HEAD" || input.ends_with("/HEAD") || NAMED_REF_REJECT.is_match(input) {
            return None;
        }
        let text = self
            .runner()
            .text(
                sv(&[
                    "rev-parse",
                    "--symbolic-full-name",
                    "--verify",
                    "--end-of-options",
                    input,
                ]),
                &self.directory,
            )
            .await;
        let reference = text.trim().to_string();
        if !FULL_REF.is_match(&reference)
            || reference.ends_with("/HEAD")
            || self.resolve(&reference).await.is_none()
        {
            return None;
        }
        let name = reference
            .strip_prefix("refs/heads/")
            .unwrap_or(&reference)
            .to_string();
        let name = REMOTE_PREFIX.replace(&name, "").into_owned();
        Some((name, reference))
    }

    /// `git rev-parse --verify HEAD`
    pub async fn has_head(&self) -> bool {
        self.runner()
            .run(
                sv(&["rev-parse", "--verify", "HEAD"]),
                &self.directory,
                None,
            )
            .await
            .exit_code
            == 0
    }

    pub(super) async fn merge_base(&self, base: &str) -> Option<String> {
        let reference = self.resolve(base).await?;
        let result = self
            .runner()
            .run(
                sv(&["merge-base", &reference, "HEAD"]),
                &self.directory,
                None,
            )
            .await;
        if result.exit_code != 0 {
            return None;
        }
        Some(result.text.trim().to_string()).filter(|v| !v.is_empty())
    }

    /// `base()`: the review base from the branch's creation reflog entry, or the default branch
    /// when it is checked out. `Ok(None)` when there is no HEAD.
    pub async fn base(&self) -> Result<Option<Base>, DiffError> {
        if !self.has_head().await {
            return Ok(None);
        }
        let Some(current) = self.current_branch().await else {
            return Err(DiffError::new("Choose a review base"));
        };
        let history: Vec<(String, String)> = self
            .runner()
            .lines(
                vec![
                    "reflog".into(),
                    "show".into(),
                    "--max-count=256".into(),
                    "--format=%H%x00%gs".into(),
                    format!("refs/heads/{current}"),
                ],
                &self.directory,
            )
            .await
            .into_iter()
            .filter_map(|line| {
                REFLOG
                    .captures(&line)
                    .map(|c| (c[1].to_string(), c[2].to_string()))
            })
            .collect();
        let renamed = history
            .iter()
            .any(|(_, message)| message.starts_with("Branch: renamed "));
        let creation = if renamed {
            None
        } else {
            history
                .iter()
                .find(|(_, message)| message.starts_with("branch: Created from "))
        };
        if let Some((commit, message)) = creation {
            let origin = &message["branch: Created from ".len()..];
            if !origin.is_empty()
                && let Some((name, reference)) = self.named_ref(origin).await
                && name != current
                && self.ancestor(commit, "HEAD").await
                && self.ancestor(commit, &reference).await
            {
                return Ok(Some(Base {
                    name,
                    reference,
                    source: BaseSource::Reflog,
                }));
            }
        }
        let root = self.default_branch().await;
        let Some(root) = root.filter(|root| root.name == current) else {
            return Err(DiffError::new("Choose a review base"));
        };
        let Some((_, reference)) = self.named_ref(&root.reference).await else {
            return Err(DiffError::new("The default review base is unavailable"));
        };
        Ok(Some(Base {
            name: root.name,
            reference,
            source: BaseSource::Default,
        }))
    }
}
