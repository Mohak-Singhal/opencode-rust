//! Git command runner for the user's checkout plus the parsing helpers shared by the status and diff
//! paths (status codes, numstat, NUL lists, temp-file cleanup).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use oc_schema::types::{FileDiff, FileStatus as Kind};
use once_cell::sync::Lazy;
use regex::Regex;

use crate::process::{self, RunOptions};

use super::UntrackedMode;

// ---------------------------------------------------------------------------- git runner

// Unlike the snapshot repository, this is the user's checkout: line endings and symlinks follow its own config, as
// `git status` does, or every CRLF checkout and symlink placeholder reads as changed (2.4.1).
const CFG: &[&str] = &[
    "--no-optional-locks",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.longpaths=true",
    "-c",
    "core.quotepath=false",
];

pub(super) static NAMED_REF_REJECT: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"[~^:@{}\s]").expect("constant regex"));
pub(super) static HEX_COMMIT: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[a-f0-9]{40,64}$").expect("constant regex"));
pub(super) static FULL_REF: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^refs/(heads|remotes)/.+").expect("constant regex"));
pub(super) static REMOTE_PREFIX: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^refs/remotes/[^/]+/").expect("constant regex"));
pub(super) static REFLOG: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^([a-f0-9]+)\x00([^\n\r]+)$").expect("constant regex"));

pub(super) struct Out {
    pub(super) exit_code: i32,
    pub(super) text: String,
    pub(super) truncated: bool,
}

#[derive(Clone, Default)]
pub(super) struct Runner {
    pub(super) index: Option<String>,
}

impl Runner {
    /// Spawn failures become exit code 1 with no output (`Effect.orElseSucceed`).
    pub(super) async fn run(&self, args: Vec<String>, cwd: &Path, max: Option<usize>) -> Out {
        let mut full: Vec<String> = CFG.iter().map(|s| s.to_string()).collect();
        full.extend(args);
        let env = self
            .index
            .iter()
            .map(|index| ("GIT_INDEX_FILE", index.clone()))
            .collect();
        match process::run(
            cwd,
            &full,
            RunOptions {
                env,
                stdin: None,
                max_output_bytes: max,
            },
        )
        .await
        {
            Ok(result) => Out {
                exit_code: result.exit_code,
                text: result.text(),
                truncated: result.stdout_truncated,
            },
            Err(_) => Out {
                exit_code: 1,
                text: String::new(),
                truncated: false,
            },
        }
    }

    pub(super) async fn text(&self, args: Vec<String>, cwd: &Path) -> String {
        self.run(args, cwd, None).await.text
    }

    pub(super) async fn lines(&self, args: Vec<String>, cwd: &Path) -> Vec<String> {
        self.text(args, cwd)
            .await
            .split('\n')
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect()
    }
}

pub(super) fn sv(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

pub(super) fn kind(code: &str) -> Kind {
    if code == "??" {
        return Kind::Added;
    }
    if code.contains('U') {
        return Kind::Modified;
    }
    if code.contains('A') && !code.contains('D') {
        return Kind::Added;
    }
    if code.contains('D') && !code.contains('A') {
        return Kind::Deleted;
    }
    Kind::Modified
}

pub(super) fn nuls(text: &str) -> Vec<&str> {
    text.split('\0').filter(|s| !s.is_empty()).collect()
}

/// `Number.parseInt(value || "0", 10)` with non-finite results as 0.
pub(super) fn parse_int(value: &str) -> u64 {
    let value = if value.is_empty() { "0" } else { value };
    let digits: String = value
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().unwrap_or(0)
}

#[derive(Debug, Clone)]
pub(super) struct Item {
    pub(super) file: String,
    pub(super) code: String,
    pub(super) status: Kind,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Stat {
    pub(super) additions: u64,
    pub(super) deletions: u64,
}

pub(super) fn numstat(text: &str) -> Vec<(String, Stat)> {
    nuls(text)
        .into_iter()
        .filter_map(|item| {
            let a = item.find('\t')?;
            let b = a + 1 + item[a + 1..].find('\t')?;
            let file = &item[b + 1..];
            if file.is_empty() {
                return None;
            }
            let adds = &item[..a];
            let dels = &item[a + 1..b];
            Some((
                file.to_string(),
                Stat {
                    additions: if adds == "-" { 0 } else { parse_int(adds) },
                    deletions: if dels == "-" { 0 } else { parse_int(dels) },
                },
            ))
        })
        .collect()
}

pub(super) fn nums(list: Vec<(String, Stat)>) -> HashMap<String, Stat> {
    // `new Map(entries)`: later duplicates win.
    list.into_iter().collect()
}

pub(super) fn merge(lists: Vec<Vec<Item>>) -> Vec<Item> {
    let mut seen = HashSet::new();
    lists
        .into_iter()
        .flatten()
        .filter(|item| seen.insert(item.file.clone()))
        .collect()
}

#[derive(Default)]
pub(super) struct Batch {
    pub(super) patches: HashMap<String, String>,
    pub(super) capped: bool,
}

#[derive(Default)]
pub(super) struct Untracked {
    pub(super) stats: HashMap<String, Stat>,
    pub(super) patches: HashMap<String, String>,
}

#[derive(Clone, Default)]
pub(super) struct GitDiffOptions {
    pub(super) context: Option<u64>,
    pub(super) target: Option<&'static str>,
    pub(super) untracked: Option<UntrackedMode>,
}

/// A folder listing that stopped early ends with an entry for the folder itself, marked `more`.
pub(super) fn with_more(mut rows: Vec<FileDiff>, folder: Option<String>) -> Vec<FileDiff> {
    if let Some(folder) = folder {
        rows.push(FileDiff {
            file: folder,
            patch: String::new(),
            additions: 0,
            deletions: 0,
            status: Kind::Added,
            more: Some(true),
        });
    }
    rows
}

/// JS default `Array.prototype.sort`: UTF-16 code unit order.
pub(super) fn utf16_cmp(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

pub(super) struct Cleanup(pub(super) Vec<PathBuf>);

impl Drop for Cleanup {
    fn drop(&mut self) {
        for file in &self.0 {
            let _ = std::fs::remove_file(file);
        }
    }
}

pub(super) fn uuid_v4() -> String {
    let bytes: [u8; 16] = rand::random();
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-4{}-a{}-{}-{}",
        &hex[0..8],
        &hex[13..16],
        &hex[17..20],
        &hex[20..24],
        &hex[24..32]
    )
}
