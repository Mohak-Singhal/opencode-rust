//! Project identification (`core/src/project.ts` resolve, `core/src/git.ts`).

use std::path::{Path, PathBuf};
use std::process::Stdio;

use oc_util::hash;

pub const GLOBAL: &str = "global";

/// `directoryID`: the deterministic fallback project id for a resolved canonical directory.
fn directory_id(directory: &Path) -> String {
    let resolved = oc_util::fs::canonicalize(directory).unwrap_or_else(|_| directory.to_path_buf());
    hash::fast(format!("directory:{}", resolved.display()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Vcs {
    Git { store: PathBuf },
    Hg { store: PathBuf },
}

impl Vcs {
    pub fn kind(&self) -> &'static str {
        match self {
            Vcs::Git { .. } => "git",
            Vcs::Hg { .. } => "hg",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Resolved {
    pub id: String,
    /// Cached legacy id (`<store>/opencode`), if any.
    pub previous: Option<String>,
    /// Worktree root of the directory.
    pub directory: PathBuf,
    /// Main worktree (canonical project directory).
    pub canonical: PathBuf,
    pub vcs: Option<Vcs>,
}

#[derive(Debug, Clone)]
pub struct GitRepo {
    pub git_directory: PathBuf,
    pub common_directory: PathBuf,
    pub worktree: PathBuf,
}

/// Runs Git; `None` when it could not start, else its exit code and stdout.
async fn git_status(cwd: &Path, args: &[&str]) -> Option<(i32, String)> {
    let out = tokio::process::Command::new(oc_git::process::git_executable())
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;
    Some((
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    ))
}

async fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    git_status(cwd, args)
        .await
        .filter(|(code, _)| *code == 0)
        .map(|(_, out)| out)
}

pub async fn discover_git(dir: &Path) -> Option<GitRepo> {
    let out = git(
        dir,
        &[
            "rev-parse",
            "--git-dir",
            "--git-common-dir",
            "--show-toplevel",
        ],
    )
    .await?;
    let mut lines = out.lines();
    let abs = |p: &str| {
        let p = PathBuf::from(p.trim());
        let p = if p.is_absolute() { p } else { dir.join(p) };
        oc_util::fs::canonicalize(&p).unwrap_or(p)
    };
    Some(GitRepo {
        git_directory: abs(lines.next()?),
        common_directory: abs(lines.next()?),
        worktree: abs(lines.next()?),
    })
}

/// Normalize a remote URL into `host/path` (`project.ts` `url` + `parts`).
pub fn normalize_remote(input: &str) -> Option<String> {
    let value = input.trim();
    if value.is_empty() {
        return None;
    }
    let parts = |host: &str, name: &str| -> Option<String> {
        let mut p = name.trim_start_matches('/').to_string();
        if let Some(s) = p.strip_suffix(".git/") {
            p = s.to_string();
        } else if let Some(s) = p.strip_suffix(".git") {
            p = s.to_string();
        }
        let p = p.trim_end_matches('/');
        if host.is_empty() || p.is_empty() {
            return None;
        }
        Some(format!("{}/{}", host.to_lowercase(), p))
    };
    if let Ok(u) = url::Url::parse(value) {
        if u.scheme() == "file" {
            return None;
        }
        return parts(u.host_str().unwrap_or(""), u.path());
    }
    let re = regex::Regex::new(r"^([^@/:]+@)?([^/:]+):(.+)$").expect("constant regex");
    let c = re.captures(value)?;
    parts(&c[2], &c[3])
}

/// The project id cached in the VCS directory; a corrupt one holding control characters is ignored (2.3.1, #62576).
fn cached(store: &Path) -> Option<String> {
    std::fs::read_to_string(store.join("opencode"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}'))
}

/// Walk up for the first `.git` or `.hg`.
fn find_vcs(start: &Path) -> Option<PathBuf> {
    let mut dir = Some(start);
    while let Some(d) = dir {
        for name in [".git", ".hg"] {
            let p = d.join(name);
            if p.exists() {
                return Some(p);
            }
        }
        dir = d.parent();
    }
    None
}

/// Whether this directory is inside a repository marker root (`Project.root`).
pub fn has_vcs_root(start: &Path) -> bool {
    find_vcs(start).is_some()
}

/// `remote(repo)`: the hashed normalized `origin` URL. `Err` when Git could not answer (exit 2,
/// no such remote, is `Ok(None)`).
async fn remote_id(repo: &GitRepo) -> Result<Option<String>, ()> {
    let (code, out) = git_status(&repo.worktree, &["remote", "get-url", "origin"])
        .await
        .ok_or(())?;
    match code {
        0 => Ok(Some(out.trim().to_string())
            .filter(|origin| !origin.is_empty())
            .and_then(|origin| normalize_remote(&origin))
            .map(|n| hash::fast(format!("git-remote:{n}")))),
        2 => Ok(None),
        _ => Err(()),
    }
}

/// `rootCommit(repo)`: the first sorted root commit; `Ok(None)` when HEAD is unborn.
async fn root_commit(repo: &GitRepo) -> Result<Option<String>, ()> {
    let (code, out) = git_status(&repo.worktree, &["rev-list", "--max-parents=0", "HEAD"])
        .await
        .ok_or(())?;
    if code == 0 {
        let mut roots: Vec<&str> = out
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        roots.sort();
        return Ok(roots.first().map(|s| s.to_string()));
    }
    // `rev-parse -q --verify` exits 1 only when HEAD doesn't resolve, i.e. it is unborn.
    match git_status(&repo.worktree, &["rev-parse", "-q", "--verify", "HEAD"]).await {
        Some((1, _)) => Ok(None),
        _ => Err(()),
    }
}

/// `gitDiscover`: failures resolve like dev (no remote / no root / own worktree) but aren't cached.
async fn git_discover(dot_git: &Path) -> (Option<Resolved>, bool) {
    let Some(repo) = discover_git(dot_git.parent().unwrap_or(Path::new("/"))).await else {
        return (None, false);
    };
    let mut cacheable = true;
    let previous = cached(&repo.common_directory);
    let remote = remote_id(&repo).await.unwrap_or_else(|_| {
        cacheable = false;
        None
    });
    let id = match remote.or_else(|| previous.clone()) {
        Some(id) => Some(id),
        None => root_commit(&repo).await.unwrap_or_else(|_| {
            cacheable = false;
            None
        }),
    };
    let canonical = if repo.git_directory == repo.common_directory {
        repo.worktree.clone()
    } else {
        match git(&repo.worktree, &["worktree", "list", "--porcelain"]).await {
            Some(out) => out
                .lines()
                .next()
                .and_then(|l| l.strip_prefix("worktree "))
                .map(PathBuf::from)
                .unwrap_or_else(|| repo.worktree.clone()),
            None => {
                cacheable = false;
                repo.worktree.clone()
            }
        }
    };
    // Upstream falls back to `directoryID(fs.resolve(canonical))` when no remote,
    // cached id, or root commit exists — not the legacy `global` id.
    let resolved = Resolved {
        id: id.unwrap_or_else(|| directory_id(&canonical)),
        previous,
        directory: repo.worktree.clone(),
        canonical,
        vcs: Some(Vcs::Git {
            store: repo.common_directory,
        }),
    };
    (Some(resolved), cacheable)
}

const GIT_CACHE_CAPACITY: usize = 512;

/// Discovery results keyed by `.git` path plus its metadata fingerprint, so repeat resolves spawn
/// no Git (`gitCache`).
#[derive(Default)]
struct GitCache {
    entries: std::collections::HashMap<String, Resolved>,
    order: std::collections::VecDeque<String>,
}

static GIT_CACHE: std::sync::LazyLock<parking_lot::Mutex<GitCache>> =
    std::sync::LazyLock::new(Default::default);

async fn git_lookup(dot_git: &Path) -> Option<Resolved> {
    let Some(fingerprint) = oc_git::git::fingerprint(dot_git) else {
        return git_discover(dot_git).await.0;
    };
    let key = format!("{}\0{fingerprint}", dot_git.display());
    if let Some(hit) = GIT_CACHE.lock().entries.get(&key).cloned() {
        return Some(hit);
    }
    let (resolved, cacheable) = git_discover(dot_git).await;
    if cacheable && let Some(resolved) = &resolved {
        let mut cache = GIT_CACHE.lock();
        if cache
            .entries
            .insert(key.clone(), resolved.clone())
            .is_none()
        {
            cache.order.push_back(key);
        }
        while cache.order.len() > GIT_CACHE_CAPACITY {
            if let Some(oldest) = cache.order.pop_front() {
                cache.entries.remove(&oldest);
            }
        }
    }
    resolved
}

pub async fn resolve(input: &Path) -> Resolved {
    let directory = oc_util::fs::canonicalize(input).unwrap_or_else(|_| input.to_path_buf());
    let native = find_vcs(&directory);
    if let Some(native) = native
        .as_ref()
        .filter(|p| p.file_name().is_some_and(|n| n == ".git"))
        && let Some(resolved) = git_lookup(native).await
    {
        return resolved;
    }
    if let Some(dot_hg) = native.filter(|p| p.file_name().is_some_and(|n| n == ".hg")) {
        let worktree = dot_hg
            .parent()
            .expect("the .hg entry has a parent directory")
            .to_path_buf();
        let previous = cached(&dot_hg);
        let id = match previous.clone() {
            Some(id) => Some(id),
            None => {
                let out = tokio::process::Command::new("hg")
                    .args(["log", "-r", "roots(all())", "-T", "{node}\n"])
                    .current_dir(&worktree)
                    .env("HGPLAIN", "1")
                    .stdin(Stdio::null())
                    .output()
                    .await
                    .ok()
                    .filter(|o| o.status.success());
                out.and_then(|o| {
                    let s = String::from_utf8_lossy(&o.stdout).into_owned();
                    let mut v: Vec<String> = s
                        .lines()
                        .map(|l| l.trim().to_string())
                        .filter(|l| !l.is_empty())
                        .collect();
                    v.sort();
                    v.into_iter().next()
                })
            }
        };
        return Resolved {
            id: id.unwrap_or_else(|| directory_id(&worktree)),
            previous,
            canonical: worktree.clone(),
            directory: worktree,
            vcs: Some(Vcs::Hg { store: dot_hg }),
        };
    }
    Resolved {
        id: directory_id(&directory),
        previous: None,
        canonical: directory.clone(),
        directory,
        vcs: None,
    }
}

mod store;
#[cfg(test)]
mod tests;

pub use store::{
    ACTIVATE_INTERVAL, Activity, SWEEP_INTERVAL_MS, activate, get, list, persist, project_json,
    resolve_and_persist, sweep,
};
