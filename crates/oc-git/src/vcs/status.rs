//! Working-tree status: tracked status listing, numstat collection, untracked file batching and
//! the public `status` view.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use oc_schema::types::FileStatus as Kind;

use crate::patch::{self, MAX_TOTAL_PATCH_BYTES, PATCH_CONTEXT_LINES, Patch};

use super::runner::{
    Cleanup, GitDiffOptions, Item, Runner, Stat, Untracked, kind, nuls, nums, numstat, parse_int,
    sv, utf16_cmp, uuid_v4,
};
use super::{
    DiffError, GitVcs, MAX_FOLDER_ENTRIES, MAX_FOLDER_SCAN, MAX_FOLDER_SCAN_MS, UntrackedMode,
    VcsFileStatus, locale_compare,
};

impl GitVcs {
    /// `statusNames`: `git status` with `--untracked-files=<normal|all>`, over `.` or the given
    /// directory entries.
    async fn status_items(&self, untracked: &str, names: Option<&[String]>) -> Vec<Item> {
        let mut args = sv(&["status", "--porcelain=v1"]);
        args.push(format!("--untracked-files={untracked}"));
        args.extend(sv(&["--no-renames", "-z", "--"]));
        match names {
            Some(names) => args.extend(names.iter().map(|name| format!(":(literal){name}"))),
            None => args.push(".".to_string()),
        }
        let text = self.runner().text(args, &self.directory).await;
        nuls(&text)
            .into_iter()
            .filter_map(|item| {
                let file = item.get(3..).unwrap_or("");
                if file.is_empty() {
                    return None;
                }
                let code = item.get(..2).unwrap_or(item).to_string();
                Some(Item {
                    file: file.to_string(),
                    status: kind(&code),
                    code,
                })
            })
            .collect()
    }

    /// `statusItems`: untracked files one by one unless the caller asks for folders. With folders,
    /// Git lists an untracked folder as one `dir/` entry, as `git status` shows it, and a directory
    /// inside such a folder lists only its immediate entries, with its subfolders again as one
    /// entry each. The second value is the folder's own `more` row when the listing stopped early.
    pub(super) async fn status_list(
        &self,
        untracked: UntrackedMode,
    ) -> (Vec<Item>, Option<String>) {
        if untracked == UntrackedMode::Files {
            return (self.status_items("all", None).await, None);
        }
        let list = self.status_items("normal", None).await;
        let prefix = crate::paths::relative(&self.worktree, &self.directory)
            .replace(std::path::MAIN_SEPARATOR, "/");
        let folder = format!("{prefix}/");
        if prefix.is_empty()
            || !list.iter().any(|item| {
                item.code == "??" && item.file.ends_with('/') && folder.starts_with(&item.file)
            })
        {
            return (list, None);
        }
        let directory = self.directory.clone();
        let mut names: Vec<String> =
            tokio::task::spawn_blocking(move || match std::fs::read_dir(&directory) {
                Ok(entries) => entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect::<Vec<String>>(),
                Err(_) => Vec::new(),
            })
            .await
            .unwrap_or_default();
        names.sort_by(|a, b| utf16_cmp(a, b));
        // Ignored entries do not list, so check entries a batch at a time until the listing fills,
        // the folder runs out, or the scan budget does.
        let mut entries: Vec<Item> = Vec::new();
        let started = std::time::Instant::now();
        let mut checked = 0usize;
        while checked < names.len()
            && entries.len() < MAX_FOLDER_ENTRIES
            && checked < MAX_FOLDER_SCAN
            && started.elapsed().as_millis() < MAX_FOLDER_SCAN_MS
        {
            let end = (checked + MAX_FOLDER_ENTRIES).min(names.len());
            let batch = &names[checked..end];
            checked += batch.len();
            entries.extend(self.status_items("normal", Some(batch)).await);
        }
        let more = (entries.len() > MAX_FOLDER_ENTRIES || checked < names.len()).then_some(folder);
        entries.truncate(MAX_FOLDER_ENTRIES);
        (entries, more)
    }

    pub(super) async fn diff_names(
        &self,
        reference: &str,
        target: Option<&str>,
    ) -> Result<Vec<Item>, DiffError> {
        let mut args = sv(&[
            "diff",
            "--no-ext-diff",
            "--no-renames",
            "--name-status",
            "-z",
            reference,
        ]);
        args.extend(target.map(str::to_string));
        args.extend(sv(&["--", "."]));
        let result = self.runner().run(args, &self.directory, None).await;
        if result.exit_code != 0 {
            return Err(DiffError::new("Unable to list Git changes"));
        }
        let list = nuls(&result.text);
        Ok(list
            .iter()
            .enumerate()
            .filter_map(|(index, code)| {
                if index % 2 != 0 {
                    return None;
                }
                let file = list.get(index + 1)?;
                Some(Item {
                    file: file.to_string(),
                    code: code.to_string(),
                    status: kind(code),
                })
            })
            .collect())
    }

    pub(super) async fn stats(&self, reference: &str, target: Option<&str>) -> Vec<(String, Stat)> {
        let mut args = sv(&[
            "diff",
            "--no-ext-diff",
            "--no-renames",
            "--numstat",
            "-z",
            reference,
        ]);
        args.extend(target.map(str::to_string));
        args.extend(sv(&["--", "."]));
        numstat(&self.runner().text(args, &self.directory).await)
    }

    fn unified(context: Option<u64>) -> String {
        format!("--unified={}", context.unwrap_or(3))
    }

    pub(super) async fn patch_file(
        &self,
        reference: &str,
        file: &str,
        options: &GitDiffOptions,
        max: usize,
    ) -> Patch {
        let mut args = sv(&["diff", "--patch", "--no-ext-diff", "--no-renames"]);
        args.push(Self::unified(options.context));
        args.push(reference.to_string());
        args.extend(options.target.map(str::to_string));
        args.extend(["--".to_string(), file.to_string()]);
        let result = self.runner().run(args, &self.worktree, Some(max)).await;
        Patch {
            text: if result.truncated {
                String::new()
            } else {
                result.text
            },
            truncated: result.truncated,
        }
    }

    pub(super) async fn patch_all(
        &self,
        reference: &str,
        options: &GitDiffOptions,
        max: usize,
    ) -> Patch {
        let mut args = sv(&["diff", "--patch", "--no-ext-diff", "--no-renames"]);
        args.push(Self::unified(options.context));
        args.push(reference.to_string());
        args.extend(options.target.map(str::to_string));
        args.extend(sv(&["--", "."]));
        let result = self.runner().run(args, &self.directory, Some(max)).await;
        Patch {
            text: result.text,
            truncated: result.truncated,
        }
    }

    pub(super) async fn patch_untracked(
        &self,
        file: &str,
        context: Option<u64>,
        max: usize,
    ) -> Patch {
        // A folder entry has no patch of its own.
        if file.ends_with('/') {
            return Patch {
                text: String::new(),
                truncated: false,
            };
        }
        let mut args = sv(&[
            "diff",
            "--no-index",
            "--patch",
            "--no-ext-diff",
            "--no-renames",
        ]);
        args.push(Self::unified(context));
        args.extend(["--".to_string(), "/dev/null".to_string(), file.to_string()]);
        let result = self.runner().run(args, &self.worktree, Some(max)).await;
        Patch {
            text: if result.truncated {
                String::new()
            } else {
                result.text
            },
            truncated: result.truncated,
        }
    }

    pub(super) async fn stat_untracked(&self, file: &str) -> Option<Stat> {
        if file.ends_with('/') {
            return None;
        }
        let result = self
            .runner()
            .run(
                sv(&["diff", "--no-index", "--numstat", "--", "/dev/null", file]),
                &self.worktree,
                Some(4096),
            )
            .await;
        if result.truncated {
            return None;
        }
        let parts: Vec<&str> = result.text.split('\t').collect();
        if parts.len() < 2 {
            return None;
        }
        Some(Stat {
            additions: if parts[0] == "-" {
                0
            } else {
                parse_int(parts[0])
            },
            deletions: if parts[1] == "-" {
                0
            } else {
                parse_int(parts[1])
            },
        })
    }

    /// Prefetches untracked stats (and patches when `patches` is set) in up to three Git processes,
    /// by recording the files intent-to-add in a throwaway index.
    pub(super) async fn untracked_batch(
        &self,
        files: &[String],
        patches: Option<&GitDiffOptions>,
    ) -> Untracked {
        let mut eligible = Vec::new();
        for file in files {
            // Directories (nested repositories) and symlinks diff differently through an index.
            if file.ends_with('/') {
                continue;
            }
            let Ok(stat) = tokio::fs::symlink_metadata(self.worktree.join(file)).await else {
                continue;
            };
            // A file this large could crowd every other file out of the batch's output budget.
            if !stat.is_file() || stat.len() > (MAX_TOTAL_PATCH_BYTES / 2) as u64 {
                continue;
            }
            eligible.push(file.clone());
        }
        // The batch costs up to three processes; for a single file the per-file commands are cheaper.
        if eligible.len() < 2 {
            return Untracked::default();
        }
        let base = std::env::temp_dir().join(format!("opencode-untracked-{}", uuid_v4()));
        let list = PathBuf::from(format!("{}.list", base.display()));
        let index = format!("{}.index", base.display());
        let _cleanup = Cleanup(vec![
            list.clone(),
            PathBuf::from(&index),
            PathBuf::from(format!("{index}.lock")),
        ]);
        if tokio::fs::write(
            &list,
            eligible
                .iter()
                .map(|f| format!("{f}\0"))
                .collect::<String>(),
        )
        .await
        .is_err()
        {
            return Untracked::default();
        }
        let runner = Runner {
            index: Some(index.clone()),
        };
        // Paths are literal so names containing pathspec magic such as `*` or `[` match only themselves.
        runner
            .run(
                vec![
                    "--literal-pathspecs".into(),
                    "-c".into(),
                    "core.splitIndex=false".into(),
                    "add".into(),
                    "--intent-to-add".into(),
                    "--force".into(),
                    "--sparse".into(),
                    "--ignore-errors".into(),
                    format!("--pathspec-from-file={}", list.display()),
                    "--pathspec-file-nul".into(),
                ],
                &self.worktree,
                None,
            )
            .await;
        let stats_future = runner.text(
            sv(&["diff", "--no-ext-diff", "--no-renames", "--numstat", "-z"]),
            &self.worktree,
        );
        let patch_future = async {
            match patches {
                Some(options) => {
                    let mut args = sv(&["diff", "--patch", "--no-ext-diff", "--no-renames"]);
                    args.push(Self::unified(Some(
                        options.context.unwrap_or(PATCH_CONTEXT_LINES),
                    )));
                    let result = runner
                        .run(args, &self.worktree, Some(MAX_TOTAL_PATCH_BYTES))
                        .await;
                    Patch {
                        text: result.text,
                        truncated: result.truncated,
                    }
                }
                None => Patch::default(),
            }
        };
        let (stats_text, patch) = tokio::join!(stats_future, patch_future);
        let wanted: HashSet<&String> = eligible.iter().collect();
        let headers: HashMap<String, &String> = eligible
            .iter()
            .map(|file| (format!("diff --git a/{file} b/{file}"), file))
            .collect();
        let stats = numstat(&stats_text)
            .into_iter()
            .filter(|(file, _)| wanted.contains(file))
            .collect();
        // Only chunks with the default `a/` and `b/` prefixes match the per-file output.
        let patches = patch::split_git_patch(&patch)
            .into_iter()
            .filter_map(|chunk| {
                let header = match chunk.find('\n') {
                    Some(end) => &chunk[..end],
                    None => {
                        let mut chars = chunk.chars();
                        chars.next_back();
                        chars.as_str()
                    }
                };
                headers
                    .get(header)
                    .map(|file| ((*file).clone(), chunk.to_string()))
            })
            .collect();
        Untracked { stats, patches }
    }

    /// `status()`: working-tree status with line counts, sorted like `localeCompare`.
    pub async fn status(&self) -> Vec<VcsFileStatus> {
        let reference = if self.has_head().await {
            Some("HEAD")
        } else {
            None
        };
        let (list, stats) = tokio::join!(self.status_items("all", None), async {
            match reference {
                Some(reference) => self.stats(reference, None).await,
                None => Vec::new(),
            }
        });
        let map = nums(stats);
        let candidates: Vec<String> = list
            .iter()
            .filter(|item| item.status == Kind::Added && !map.contains_key(&item.file))
            .map(|item| item.file.clone())
            .collect();
        let untracked = self.untracked_batch(&candidates, None).await;
        let mut sorted = list;
        sorted.sort_by(|a, b| locale_compare(&a.file, &b.file));
        let mut out = Vec::new();
        for item in sorted {
            let stat = match map.get(&item.file) {
                Some(stat) => Some(*stat),
                None if item.status == Kind::Added => match untracked.stats.get(&item.file) {
                    Some(stat) => Some(*stat),
                    None => self.stat_untracked(&item.file).await,
                },
                None => None,
            };
            out.push(VcsFileStatus {
                file: item.file,
                additions: stat.map(|s| s.additions).unwrap_or(0),
                deletions: stat.map(|s| s.deletions).unwrap_or(0),
                status: item.status,
            });
        }
        out
    }
}
