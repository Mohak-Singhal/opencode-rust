//! npm plugin packages in upstream's cache layout (`packages/util/src/npm.ts`), installed with
//! `bun add` instead of in-process Arborist.
//!
//! Layout: `<cache>/npm/<key>/<generation>/node_modules/<name>`; key = `<name>@<spec>` for
//! registry specs (`latest` when bare), `git-<slug>-<sha256(spec)[0..12]>` for git specs, the raw
//! spec otherwise (Windows-illegal characters → `_`). Installs go to `.staging-<ms>-<uuid>` and
//! are renamed to `max(now, newest + 1)`; the current generation is the highest numeric child.
//! Lifecycle scripts are disabled (`--ignore-scripts`), versions saved exactly (`--exact`). Install
//! is serialized per directory with the cross-process lock `npm-install:<dir>`. Bun reads
//! `.npmrc` (registry, auth) like npm.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::protocol::Installed;

const RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const STAGING_RETENTION: Duration = Duration::from_secs(60 * 60);

/// A generation directory's name: digits only (`/^\d+$/`).
fn is_generation(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit())
}

/// Install failures.
#[derive(Debug, thiserror::Error)]
pub enum NpmError {
    #[error("Failed to install {pkg}: {message}")]
    Install { pkg: String, message: String },
    #[error("{0}")]
    Io(String),
}

/// The npm cache rooted at `<Global.cache>/npm`.
#[derive(Debug, Clone)]
pub struct Npm {
    pub root: PathBuf,
    /// Lock root (`<Global.state>/locks`).
    pub locks: PathBuf,
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

impl Npm {
    pub fn new(cache: &Path, locks: PathBuf) -> Self {
        Self {
            root: cache.join("npm"),
            locks,
        }
    }

    pub fn directory(&self, pkg: &str) -> PathBuf {
        self.root.join(cache_key(pkg))
    }

    /// Numeric generations, ascending.
    /// The completed generations of `dir`, oldest first: numeric children, except one that 2.4.1's plugin
    /// auto-update rejected after it failed to load (a `<generation>.rejected` marker next to it, #65056).
    pub fn generations(dir: &Path) -> Vec<u128> {
        let names: Vec<String> = std::fs::read_dir(dir)
            .map(|r| {
                r.flatten()
                    .filter_map(|e| e.file_name().into_string().ok())
                    .collect()
            })
            .unwrap_or_default();
        let mut out: Vec<u128> = names
            .iter()
            .filter(|n| is_generation(n) && !names.contains(&format!("{n}.rejected")))
            .filter_map(|n| n.parse().ok())
            .collect();
        out.sort();
        out
    }

    pub fn current(dir: &Path) -> Option<PathBuf> {
        Self::generations(dir)
            .last()
            .map(|g| dir.join(g.to_string()))
    }

    fn installed_name(pkg: &str, dir: &Path, target: Option<&Target>) -> String {
        match target {
            Some(Target::Registry { name, .. })
            | Some(Target::Git {
                name: Some(name), ..
            }) => return name.clone(),
            _ => {}
        }
        read_json(&dir.join("package.json"))
            .and_then(|m| m.get("dependencies")?.as_object()?.keys().next().cloned())
            .unwrap_or_else(|| pkg.to_string())
    }

    fn git_revision(resolved: &str) -> Option<String> {
        let hash = resolved.rsplit('#').next()?;
        let hash = hash.split("::").next().unwrap_or(hash);
        is_hex_commit(hash).then(|| hash.to_string())
    }

    /// Git revision recorded by the installer (npm `package-lock.json` or bun's `bun.lock`).
    fn installed_revision(root: &Path, name: &str, target: &Target) -> Option<String> {
        let dir = root.join("node_modules").join(name);
        if let Target::Registry { .. } = target {
            return read_json(&dir.join("package.json"))?
                .get("version")?
                .as_str()
                .map(String::from);
        }
        for file in [
            root.join("package-lock.json"),
            root.join("node_modules").join(".package-lock.json"),
        ] {
            if let Some(resolved) = read_json(&file).and_then(|l| {
                l.get("packages")?
                    .get(format!("node_modules/{name}"))?
                    .get("resolved")?
                    .as_str()
                    .map(String::from)
            }) && let Some(rev) = Self::git_revision(&resolved)
            {
                return Some(rev);
            }
        }
        // bun.lock is JSONC; find the entry for `name` and take its `#<sha>`.
        let lock = std::fs::read_to_string(root.join("bun.lock")).ok()?;
        let needle = format!("\"{name}\": [");
        let start = lock.find(&needle)? + needle.len();
        let entry = &lock[start
            ..lock[start..]
                .find(']')
                .map(|e| start + e)
                .unwrap_or(lock.len())];
        entry
            .split('"')
            .filter(|s| s.contains('#'))
            .find_map(Self::git_revision)
    }

    fn metadata(root: &Path, name: &str, dir: &Path, target: Option<&Target>) -> Installed {
        let manifest_version = read_json(&dir.join("package.json"))
            .and_then(|m| m.get("version")?.as_str().map(String::from));
        let revision = target
            .and_then(|t| Self::installed_revision(root, name, t))
            .or_else(|| manifest_version.clone().filter(|_| target.is_some()));
        let version = match target {
            Some(Target::Git { .. }) => revision.clone(),
            _ => manifest_version,
        };
        Installed {
            directory: dir.to_string_lossy().into_owned(),
            name: name.to_string(),
            version,
            revision,
        }
    }

    /// `Npm.resolve`: what is on disk, without installing. `exists` tells whether it is installed.
    pub fn resolve(&self, pkg: &str) -> (Installed, bool) {
        let target = parse(pkg);
        let root = self.directory(pkg);
        let generation = Self::current(&root);
        let base = generation.clone().unwrap_or_else(|| root.clone());
        let name = Self::installed_name(pkg, &base, target.as_ref());
        let dir = base.join("node_modules").join(&name);
        if !dir.exists() {
            return (
                Installed {
                    directory: dir.to_string_lossy().into_owned(),
                    name,
                    version: None,
                    revision: None,
                },
                false,
            );
        }
        (Self::metadata(&base, &name, &dir, target.as_ref()), true)
    }

    /// `Npm.add`: installs unless the current generation already has the package.
    pub async fn add(&self, bun: &Path, pkg: &str) -> Result<Installed, NpmError> {
        self.install(bun, pkg, false).await
    }

    /// `Npm.check`: whether a newer revision of a mutable spec is available (the registry's
    /// resolution of the spec through `bun info`, or the Git ref through `git ls-remote`).
    pub async fn check(&self, bun: &Path, pkg: &str) -> Result<bool, NpmError> {
        let failed = |message: String| NpmError::Install {
            pkg: pkg.into(),
            message,
        };
        let target = parse(pkg).ok_or_else(|| {
            failed("Package checks only support registry and Git package specs".into())
        })?;
        let mutable = match &target {
            Target::Registry { mutable, .. } | Target::Git { mutable, .. } => *mutable,
        };
        if !mutable {
            return Ok(false);
        }
        let (installed, exists) = self.resolve(pkg);
        if !exists {
            return Err(failed(format!("Package is not installed: {pkg}")));
        }
        let root = Self::current(&self.directory(pkg)).unwrap_or_else(|| self.directory(pkg));
        let available = match &target {
            Target::Registry { name, spec, .. } => {
                let out = tokio::process::Command::new(bun)
                    .args(["info", &format!("{name}@{spec}"), "version", "--json"])
                    .current_dir(&root)
                    .stdin(std::process::Stdio::null())
                    .output()
                    .await
                    .map_err(|e| failed(e.to_string()))?;
                if !out.status.success() {
                    return Err(failed(
                        String::from_utf8_lossy(&out.stderr).trim().to_string(),
                    ));
                }
                let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
                serde_json::from_str::<serde_json::Value>(&text)
                    .ok()
                    .and_then(|v| match v {
                        serde_json::Value::String(s) => Some(s),
                        serde_json::Value::Array(a) => {
                            a.last().and_then(|v| v.as_str().map(String::from))
                        }
                        _ => None,
                    })
                    .or_else(|| (!text.is_empty()).then_some(text))
            }
            Target::Git { .. } => {
                let spec = pkg
                    .split_once('@')
                    .filter(|(n, r)| {
                        !n.is_empty() && !n.contains(['/', ':']) && r.contains(['/', ':'])
                    })
                    .map(|(_, r)| r)
                    .unwrap_or(pkg);
                let (url, reference) = spec.split_once('#').unwrap_or((spec, "HEAD"));
                let url = url.strip_prefix("git+").unwrap_or(url);
                let url = match url.strip_prefix("github:") {
                    Some(repo) => format!("https://github.com/{repo}.git"),
                    None => url.to_string(),
                };
                let out = tokio::process::Command::new("git")
                    .args(["ls-remote", &url, reference])
                    .stdin(std::process::Stdio::null())
                    .output()
                    .await
                    .map_err(|e| failed(e.to_string()))?;
                String::from_utf8_lossy(&out.stdout)
                    .split_whitespace()
                    .next()
                    .map(String::from)
            }
        };
        let available =
            available.ok_or_else(|| failed(format!("Package revision not found: {pkg}")))?;
        let current = match &target {
            Target::Git { .. } => installed.revision.clone(),
            Target::Registry { .. } => installed.version.clone(),
        };
        Ok(current.as_deref() != Some(available.as_str()))
    }

    /// `Npm.update`: reinstalls mutable specs, then garbage-collects generations.
    pub async fn update(&self, bun: &Path, pkg: &str) -> Result<Installed, NpmError> {
        let mutable = match parse(pkg) {
            Some(Target::Registry { mutable, .. } | Target::Git { mutable, .. }) => mutable,
            None => {
                return Err(NpmError::Install {
                    pkg: pkg.into(),
                    message: "Package updates only support registry and Git package specs".into(),
                });
            }
        };
        if !mutable {
            return self.add(bun, pkg).await;
        }
        let installed = self.install(bun, pkg, true).await?;
        Self::collect(&self.directory(pkg));
        Ok(installed)
    }

    async fn install(&self, bun: &Path, pkg: &str, update: bool) -> Result<Installed, NpmError> {
        let target = parse(pkg);
        let dir = self.directory(pkg);
        let lock = oc_util::flock::acquire(
            &self.locks,
            &format!("npm-install:{}", dir.display()),
            Default::default(),
        )
        .await
        .map_err(|e| NpmError::Io(e.to_string()))?;
        let result = self
            .install_locked(bun, pkg, target.as_ref(), &dir, update)
            .await;
        let _ = lock.release();
        result
    }

    async fn install_locked(
        &self,
        bun: &Path,
        pkg: &str,
        target: Option<&Target>,
        dir: &Path,
        update: bool,
    ) -> Result<Installed, NpmError> {
        let failed = |message: String| NpmError::Install {
            pkg: pkg.to_string(),
            message,
        };
        let active = Self::current(dir);
        let name = Self::installed_name(pkg, active.as_deref().unwrap_or(dir), target);
        if let Some(active) = &active
            && !update
            && active.join("node_modules").join(&name).exists()
        {
            return Ok(Self::metadata(
                active,
                &name,
                &active.join("node_modules").join(&name),
                target,
            ));
        }
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(|e| failed(e.to_string()))?;
        let root = oc_util::fs::canonicalize_async(dir)
            .await
            .map_err(|e| failed(e.to_string()))?;
        let staging = root.join(format!(
            ".staging-{}-{:032x}",
            now_ms(),
            rand::random::<u128>()
        ));
        let staged = async {
            tokio::fs::create_dir_all(&staging)
                .await
                .map_err(|e| failed(e.to_string()))?;
            tokio::fs::write(staging.join("package.json"), "{}\n")
                .await
                .map_err(|e| failed(e.to_string()))?;
            // Keep the user's registry configuration (`.npmrc` next to the cache dir, as upstream's NpmConfig).
            if let Ok(npmrc) = tokio::fs::read(dir.join(".npmrc")).await {
                let _ = tokio::fs::write(staging.join(".npmrc"), npmrc).await;
            }
            let mut command = tokio::process::Command::new(bun);
            command
                .arg("add")
                .arg(pkg)
                .args([
                    "--ignore-scripts",
                    "--exact",
                    "--no-progress",
                    "--no-summary",
                ])
                .current_dir(&staging)
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true);
            if update {
                command.arg("--force");
            }
            // The Claude Agent SDK is only used for its transcript file functions: never fetch its optional
            // native Claude Code binaries (or the peers its query API needs).
            if pkg.starts_with("@anthropic-ai/claude-agent-sdk@") {
                command.args(["--omit=optional", "--omit=peer"]);
            }
            let output = command.output().await.map_err(|e| failed(e.to_string()))?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                return Err(failed(if stderr.is_empty() {
                    format!("bun add exited with {}", output.status)
                } else {
                    stderr
                }));
            }
            let name = Self::installed_name(pkg, &staging, target);
            let package = staging.join("node_modules").join(&name);
            if !package.is_dir() {
                return Err(failed(format!(
                    "package directory missing after install: {name}"
                )));
            }
            Ok(Self::metadata(&staging, &name, &package, target))
        }
        .await;
        let staged = match staged {
            Ok(staged) => staged,
            Err(error) => {
                let _ = tokio::fs::remove_dir_all(&staging).await;
                return Err(error);
            }
        };
        if let Some(active) = &active {
            let current = Self::metadata(
                active,
                &name,
                &active.join("node_modules").join(&name),
                target,
            );
            if current.revision.is_some() && current.revision == staged.revision {
                let _ = tokio::fs::remove_dir_all(&staging).await;
                return Ok(current);
            }
        }
        let newest = Self::generations(dir).last().copied().unwrap_or(0);
        let generation = dir.join(now_ms().max(newest + 1).to_string());
        tokio::fs::rename(&staging, &generation)
            .await
            .map_err(|e| failed(e.to_string()))?;
        let package = generation.join("node_modules").join(&staged.name);
        Ok(Installed {
            directory: package.to_string_lossy().into_owned(),
            ..staged
        })
    }

    /// `collect`: keeps the newest two generations, drops others older than 7 days and stagings
    /// older than an hour.
    pub fn collect(dir: &Path) {
        let now = now_ms();
        let completed = Self::generations(dir);
        let keep: Vec<String> = completed
            .iter()
            .rev()
            .take(2)
            .map(|g| g.to_string())
            .collect();
        let Ok(read) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in read.flatten() {
            let Some(name) = entry.file_name().to_str().map(String::from) else {
                continue;
            };
            let generation = name.strip_suffix(".rejected").unwrap_or(&name);
            let (timestamp, max_age) = if is_generation(generation) {
                (generation.parse::<u128>().ok(), RETENTION)
            } else if let Some(rest) = name.strip_prefix(".staging-") {
                (
                    rest.split('-').next().and_then(|n| n.parse().ok()),
                    STAGING_RETENTION,
                )
            } else {
                (None, RETENTION)
            };
            let Some(timestamp) = timestamp else { continue };
            if keep.contains(&name) || now.saturating_sub(timestamp) <= max_age.as_millis() {
                continue;
            }
            let path = entry.path();
            let removed = if path.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            if let Err(error) = removed {
                tracing::warn!(dir = %dir.display(), name, %error, "failed to remove stale npm generation");
            }
        }
    }
}

mod spec;

use self::spec::is_hex_commit;
pub use self::spec::{Target, cache_key, installs, is_installable, parse, sanitize};

#[cfg(test)]
mod tests;
