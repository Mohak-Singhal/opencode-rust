//! Diff production: working-tree and review diffs, per-file patches and the folder-aware file list.

use std::collections::HashMap;

use oc_schema::types::{FileDiff, FileStatus as Kind};

use crate::patch::{self, MAX_PATCH_BYTES, MAX_TOTAL_PATCH_BYTES, PATCH_CONTEXT_LINES};

use super::runner::{Batch, GitDiffOptions, Item, Stat, merge, nums, with_more};
use super::{DiffError, DiffOptions, GitVcs, Mode, apply_total_patch_budget, locale_compare};

impl GitVcs {
    /// `diff(mode, {context, base})` as the provider implements it. The `Vcs` service then applies
    /// [`apply_total_patch_budget`] (see [`GitVcs::review_diff`]).
    pub async fn diff(
        &self,
        mode: Mode,
        options: &DiffOptions,
    ) -> Result<Vec<FileDiff>, DiffError> {
        let git_options = GitDiffOptions {
            context: options.context,
            target: None,
            untracked: options.untracked,
        };
        if mode == Mode::Working {
            let reference = if self.has_head().await {
                Some("HEAD")
            } else {
                None
            };
            return self.track(reference, &git_options).await;
        }
        if !self.has_head().await {
            return if mode == Mode::Committed {
                Ok(Vec::new())
            } else {
                self.track(None, &git_options).await
            };
        }
        let base = match &options.base {
            Some(base) => Some(base.clone()),
            None => self.default_branch().await.map(|root| root.reference),
        };
        let reference = match &base {
            Some(base) => self.merge_base(base).await,
            None => None,
        };
        let Some(reference) = reference else {
            return Err(DiffError::new(match base {
                Some(base) => format!("No merge base available for {base}"),
                None => "No review base available".to_string(),
            }));
        };
        let options = GitDiffOptions {
            context: options.context,
            target: if mode == Mode::Committed {
                Some("HEAD")
            } else {
                None
            },
            untracked: options.untracked,
        };
        self.diff_against_ref(&reference, &options).await
    }

    /// `Vcs.diff`: provider diff with `context ?? PATCH_CONTEXT_LINES`, then the 10 MB total budget.
    pub async fn review_diff(
        &self,
        mode: Mode,
        options: &DiffOptions,
    ) -> Result<Vec<FileDiff>, DiffError> {
        let options = DiffOptions {
            context: Some(options.context.unwrap_or(PATCH_CONTEXT_LINES)),
            base: options.base.clone(),
            untracked: options.untracked,
        };
        Ok(apply_total_patch_budget(self.diff(mode, &options).await?))
    }

    async fn track(
        &self,
        reference: Option<&str>,
        options: &GitDiffOptions,
    ) -> Result<Vec<FileDiff>, DiffError> {
        match reference {
            None => {
                let (list, more) = self
                    .status_list(options.untracked.unwrap_or_default())
                    .await;
                Ok(with_more(
                    self.files(None, list, HashMap::new(), Batch::default(), options)
                        .await,
                    more,
                ))
            }
            Some(reference) => self.diff_against_ref(reference, options).await,
        }
    }

    async fn diff_against_ref(
        &self,
        reference: &str,
        options: &GitDiffOptions,
    ) -> Result<Vec<FileDiff>, DiffError> {
        let (list, stats, (extra, more)) = tokio::join!(
            self.diff_names(reference, options.target),
            self.stats(reference, options.target),
            async {
                if options.target.is_some() {
                    (Vec::new(), None)
                } else {
                    self.status_list(options.untracked.unwrap_or_default())
                        .await
                }
            }
        );
        let list = list?;
        let batch = self.batch_patches(reference, &list, options).await;
        let merged = merge(vec![
            list,
            extra.into_iter().filter(|item| item.code == "??").collect(),
        ]);
        Ok(with_more(
            self.files(Some(reference), merged, nums(stats), batch, options)
                .await,
            more,
        ))
    }

    async fn batch_patches(
        &self,
        reference: &str,
        list: &[Item],
        options: &GitDiffOptions,
    ) -> Batch {
        if list.is_empty() {
            return Batch::default();
        }
        let result = self
            .patch_all(
                reference,
                &GitDiffOptions {
                    context: Some(options.context.unwrap_or(PATCH_CONTEXT_LINES)),
                    target: options.target,
                    untracked: None,
                },
                MAX_TOTAL_PATCH_BYTES,
            )
            .await;
        Batch {
            patches: patch::chunks_by_file(&result, |index| {
                list.get(index).map(|item| item.file.clone())
            }),
            capped: result.truncated,
        }
    }

    async fn native_patch(
        &self,
        reference: Option<&str>,
        item: &Item,
        options: &GitDiffOptions,
    ) -> String {
        let context = Some(options.context.unwrap_or(PATCH_CONTEXT_LINES));
        let result = match reference {
            Some(reference) if item.code != "??" => {
                self.patch_file(
                    reference,
                    &item.file,
                    &GitDiffOptions {
                        context,
                        target: options.target,
                        untracked: None,
                    },
                    MAX_PATCH_BYTES,
                )
                .await
            }
            _ => {
                self.patch_untracked(&item.file, context, MAX_PATCH_BYTES)
                    .await
            }
        };
        if !result.truncated && !result.text.is_empty() {
            return result.text;
        }
        patch::empty_patch(&item.file)
    }

    async fn patch_for_item(
        &self,
        reference: Option<&str>,
        item: &Item,
        batch: &Batch,
        untracked: &HashMap<String, String>,
        capped: bool,
        options: &GitDiffOptions,
    ) -> String {
        if capped {
            return patch::empty_patch(&item.file);
        }
        if let Some(batched) = batch.patches.get(&item.file) {
            return batched.clone();
        }
        if item.code != "??" && batch.capped {
            return patch::empty_patch(&item.file);
        }
        if (item.code == "??" || reference.is_none())
            && let Some(prefetched) = untracked.get(&item.file)
        {
            return prefetched.clone();
        }
        self.native_patch(reference, item, options).await
    }

    async fn files(
        &self,
        reference: Option<&str>,
        list: Vec<Item>,
        map: HashMap<String, Stat>,
        batch: Batch,
        options: &GitDiffOptions,
    ) -> Vec<FileDiff> {
        let candidates: Vec<String> = list
            .iter()
            .filter(|item| {
                item.code == "??"
                    || reference.is_none()
                    || (options.target.is_none()
                        && item.status == Kind::Added
                        && !map.contains_key(&item.file))
            })
            .map(|item| item.file.clone())
            .collect();
        let untracked = self.untracked_batch(&candidates, Some(options)).await;
        let mut sorted = list;
        sorted.sort_by(|a, b| locale_compare(&a.file, &b.file));
        let mut next = Vec::new();
        let mut total = 0usize;
        let mut capped = false;
        for item in sorted {
            let stat = match map.get(&item.file) {
                Some(stat) => Some(*stat),
                None if options.target.is_none() && item.status == Kind::Added => {
                    match untracked.stats.get(&item.file) {
                        Some(stat) => Some(*stat),
                        None => self.stat_untracked(&item.file).await,
                    }
                }
                None => None,
            };
            let patch_text = self
                .patch_for_item(
                    reference,
                    &item,
                    &batch,
                    &untracked.patches,
                    capped,
                    options,
                )
                .await;
            let (patch_text, result_capped) = if capped {
                (patch_text, true)
            } else if total + patch_text.len() <= MAX_TOTAL_PATCH_BYTES {
                (patch_text, false)
            } else {
                (patch::empty_patch(&item.file), true)
            };
            capped = capped || result_capped;
            if !capped {
                total += patch_text.len();
                capped = total >= MAX_TOTAL_PATCH_BYTES;
            }
            next.push(FileDiff {
                file: item.file,
                patch: patch_text,
                additions: stat.map(|s| s.additions).unwrap_or(0),
                deletions: stat.map(|s| s.deletions).unwrap_or(0),
                status: item.status,
                more: None,
            });
        }
        next
    }
}
