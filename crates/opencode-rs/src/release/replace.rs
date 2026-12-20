//! Transactional installation and rollback of `opencode-rs` and both Bun workers.
//!
//! Safety model:
//! - Only one upgrade runs at a time (`oc_util::flock::acquire("cli-upgrade")`).
//! - Before starting, any interrupted transaction recorded in
//!   `.opencode-rs-upgrade-txn.json` is recovered (rolled back to the backup if
//!   it was interrupted mid-swap, or cleaned up if already committed).
//! - All three executables (`opencode-rs`, `opencode-rs-codemode-bun-worker`,
//!   `opencode-rs-bun-fetch-worker`) are staged together in a transaction
//!   staging directory on the same filesystem, given executable permissions,
//!   and validated before any target file is touched.
//! - Previous executables are copied to a backup directory before the journal
//!   advances to `swapping`.
//! - If any swap fails, all previously swapped executables are restored from
//!   backup. If rollback itself fails, backup and journal files are preserved so
//!   the next invocation recovers automatically.
//! - User configuration, sessions, data, and state directories are never touched.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use oc_util::Global;
use serde::{Deserialize, Serialize};

use super::archive::{Progress, download_verified, extract_all, required_executables};
use super::error::UpgradeError;
use super::github::Release;
use super::version::AppVersion;
use super::{CHECK_INTERVAL, RELEASES};

const JOURNAL_FILE: &str = ".opencode-rs-upgrade-txn.json";
const STAGE_PREFIX: &str = ".opencode-rs-stage-";
const BACKUP_PREFIX: &str = ".opencode-rs-backup-";

/// Failure-injection points for transactional install/rollback tests.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailPoint {
    AfterStage,
    AfterBackup,
    MidSwap(usize),
    AfterSwap,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum TxnPhase {
    Staging,
    BackedUp,
    Swapping,
    Committed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct TxnFile {
    name: String,
    had_previous: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct TxnJournal {
    txn_id: String,
    version: String,
    phase: TxnPhase,
    stage_dir: String,
    backup_dir: String,
    files: Vec<TxnFile>,
}

/// The real path of the running executable.
pub fn executable() -> Result<PathBuf, UpgradeError> {
    let exe = std::env::current_exe().map_err(|e| {
        UpgradeError::new(
            "Could not find the opencode-rs executable",
            e.to_string(),
            "Replace the binary yourself.",
        )
    })?;
    Ok(oc_util::fs::canonicalize(&exe).unwrap_or(exe))
}

fn file_name(exe: &Path) -> String {
    exe.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "opencode-rs".into())
}

/// Fails unless the directory of `exe` can take a new file (checked before downloading anything).
pub fn check_writable(exe: &Path, page: &str) -> Result<(), UpgradeError> {
    let dir = exe.parent().unwrap_or(Path::new("."));
    let probe = dir.join(format!(
        ".{}.upgrade-probe-{}",
        file_name(exe),
        std::process::id()
    ));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            Ok(())
        }
        Err(e) => Err(UpgradeError::new(
            format!("Cannot replace {}", exe.display()),
            format!("{} is not writable by this user ({e}).", dir.display()),
            if cfg!(windows) {
                format!(
                    "Run opencode-rs upgrade from an administrator terminal, or download the release from {page} and replace the binary yourself."
                )
            } else {
                format!(
                    "Run sudo opencode-rs upgrade, or download the release from {page} and replace the binary yourself."
                )
            },
        )),
    }
}

/// Where a Windows upgrade moves the running executable.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn old_path(exe: &Path) -> PathBuf {
    exe.with_file_name(format!("{}.old", file_name(exe)))
}

/// Removes executables that earlier Windows upgrades moved aside (`opencode-rs.exe.old`, `opencode-rs.exe.old-<pid>`).
/// They stay while a process still runs from them. Does nothing elsewhere.
pub fn cleanup_old() {
    if !cfg!(windows) {
        return;
    }
    let Ok(exe) = executable() else { return };
    let (Some(dir), prefix) = (exe.parent(), format!("{}.old", file_name(&exe))) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name == prefix || name.starts_with(&format!("{prefix}-")) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// The staging file next to `exe` (single-binary helper).
fn staging_path(exe: &Path) -> PathBuf {
    let pid = std::process::id();
    if cfg!(windows) {
        let stem = exe
            .file_stem()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "opencode-rs".into());
        exe.with_file_name(format!("{stem}.upgrade-{pid}.exe"))
    } else {
        exe.with_file_name(format!(".{}.upgrade-{pid}", file_name(exe)))
    }
}

/// Removes stale staging/backup directories left by crashed upgrades older than a day.
fn remove_stale_staging(exe: &Path) {
    let Some(dir) = exe.parent() else { return };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let single_prefix = staging_path(exe)
        .file_name()
        .map(|n| {
            n.to_string_lossy()
                .trim_end_matches(".exe")
                .trim_end_matches(|c: char| c.is_ascii_digit())
                .to_string()
        })
        .unwrap_or_default();
    let journal_exists = dir.join(JOURNAL_FILE).exists();
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > CHECK_INTERVAL);
        if !old {
            continue;
        }
        if !single_prefix.is_empty() && name.starts_with(&single_prefix) {
            let _ = std::fs::remove_file(e.path());
        } else if !journal_exists
            && (name.starts_with(STAGE_PREFIX) || name.starts_with(BACKUP_PREFIX))
        {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

fn write_journal(dir: &Path, journal: &TxnJournal) -> std::io::Result<()> {
    let tmp = dir.join(format!("{JOURNAL_FILE}.tmp"));
    let path = dir.join(JOURNAL_FILE);
    let data = serde_json::to_vec_pretty(journal).map_err(std::io::Error::other)?;
    std::fs::write(&tmp, &data)?;
    if let Ok(f) = std::fs::File::open(&tmp) {
        let _ = f.sync_all();
    }
    std::fs::rename(&tmp, &path)?;
    sync_dir(dir);
    Ok(())
}

fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

fn restore_from_backup(dir: &Path, journal: &TxnJournal) -> Result<(), Vec<String>> {
    let backup_dir = dir.join(&journal.backup_dir);
    let mut errors = Vec::new();
    for entry in &journal.files {
        let target = dir.join(&entry.name);
        if entry.had_previous {
            let bak = backup_dir.join(&entry.name);
            if !bak.exists() {
                errors.push(format!("missing backup file {}", bak.display()));
                continue;
            }
            let tmp_restore = dir.join(format!(".{}.restore-{}", entry.name, journal.txn_id));
            if let Err(e) = std::fs::copy(&bak, &tmp_restore) {
                errors.push(format!("copy backup {} failed: {e}", entry.name));
                continue;
            }
            #[cfg(unix)]
            if let Ok(meta) = std::fs::metadata(&bak) {
                let _ = std::fs::set_permissions(&tmp_restore, meta.permissions());
            }
            if let Err(e) = swap(&tmp_restore, &target) {
                let _ = std::fs::remove_file(&tmp_restore);
                errors.push(format!("restore {} failed: {e}", entry.name));
            }
        } else if target.exists()
            && let Err(e) = std::fs::remove_file(&target)
        {
            errors.push(format!("remove newly placed {} failed: {e}", entry.name));
        }
    }
    sync_dir(dir);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Recovers any interrupted transactional upgrade in `install_dir`.
/// Returns `Ok(true)` when a journal was found and handled, `Ok(false)` when clean.
pub fn recover_interrupted(install_dir: &Path) -> Result<bool, UpgradeError> {
    let journal_path = install_dir.join(JOURNAL_FILE);
    if !journal_path.exists() {
        return Ok(false);
    }
    let raw = std::fs::read_to_string(&journal_path).map_err(|e| {
        UpgradeError::new(
            "Could not read interrupted upgrade journal",
            format!("{}: {e}", journal_path.display()),
            "Inspect the installation directory before upgrading again.",
        )
    })?;
    let journal: TxnJournal = serde_json::from_str(&raw).map_err(|e| {
        UpgradeError::new(
            "Corrupt upgrade recovery journal",
            format!("{}: {e}", journal_path.display()),
            "Inspect the installation directory and remove the journal once verified.",
        )
    })?;
    // A hostile/corrupt journal must never point recovery deletions outside
    // the installation directory: every recorded path must be a plain
    // relative descendant (no absolute paths, no `..`).
    let rel_safe = |rel: &str| -> bool {
        let p = Path::new(rel);
        !rel.is_empty()
            && !p.is_absolute()
            && p.components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
    };
    if !rel_safe(&journal.stage_dir)
        || !rel_safe(&journal.backup_dir)
        || journal.files.iter().any(|f| !rel_safe(&f.name))
    {
        return Err(UpgradeError::new(
            "Unsafe upgrade recovery journal",
            format!(
                "{} records paths outside the installation directory; refusing to act on it.",
                journal_path.display()
            ),
            "Inspect the installation directory and remove the journal once verified.",
        ));
    }
    match journal.phase {
        TxnPhase::BackedUp | TxnPhase::Swapping => {
            tracing::warn!(
                txn = %journal.txn_id,
                version = %journal.version,
                phase = ?journal.phase,
                "recovering interrupted upgrade transaction by rolling back"
            );
            if let Err(errs) = restore_from_backup(install_dir, &journal) {
                return Err(UpgradeError::new(
                    "Failed to recover interrupted upgrade",
                    format!(
                        "Backup at {} was preserved. Errors: {}",
                        install_dir.join(&journal.backup_dir).display(),
                        errs.join("; ")
                    ),
                    "Restore the backed-up executables manually, then retry opencode-rs upgrade.",
                ));
            }
        }
        TxnPhase::Staging | TxnPhase::Committed => {
            tracing::info!(
                txn = %journal.txn_id,
                phase = ?journal.phase,
                "cleaning up leftover upgrade transaction artifacts"
            );
        }
    }
    let _ = std::fs::remove_dir_all(install_dir.join(&journal.stage_dir));
    let _ = std::fs::remove_dir_all(install_dir.join(&journal.backup_dir));
    let _ = std::fs::remove_file(&journal_path);
    sync_dir(install_dir);
    Ok(true)
}

/// Runs `bin --version` with empty home, config, data, state and cache directories and checks that it reports
/// `version`.
async fn sanity_check(bin: &Path, version: &AppVersion) -> Result<(), String> {
    let root = std::env::temp_dir().join(format!(
        "opencode-rs-upgrade-check-{}-{:08x}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let result = async {
        for d in ["home", "config", "data", "state", "cache"] {
            tokio::fs::create_dir_all(root.join(d))
                .await
                .map_err(|e| e.to_string())?;
        }
        let mut cmd = tokio::process::Command::new(bin);
        cmd.arg("--version")
            .env("HOME", root.join("home"))
            .env("USERPROFILE", root.join("home"))
            .env("OPENCODE_TEST_HOME", root.join("home"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("OPENCODE_DISABLE_AUTOUPDATE", "1")
            .env("NO_COLOR", "1")
            .env_remove("OPENCODE_CONFIG_DIR")
            .env_remove("OPENCODE_CONFIG")
            .env_remove("OPENCODE_CONFIG_CONTENT")
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        let out = tokio::time::timeout(Duration::from_secs(30), cmd.output())
            .await
            .map_err(|_| "opencode-rs --version did not finish within 30 seconds".to_string())?
            .map_err(|e| format!("could not run it: {e}"))?;
        let stdout = crate::cli::help::strip_ansi(&String::from_utf8_lossy(&out.stdout));
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!(
                "opencode-rs --version exited with {}: {}",
                out.status,
                stderr.trim()
            ));
        }
        let compat = version.compatibility();
        let ok = stdout.contains(&format!("opencode-rs v{version}+"))
            || stdout.contains(&format!("opencode-rs v{version} "))
            || stdout.trim() == format!("opencode-rs v{version}")
            || (version.rs == 0 && stdout.contains(&format!("opencode-rs v{compat}+")));
        if !ok {
            return Err(format!(
                "opencode-rs --version printed {:?}, not version {version}",
                stdout.trim()
            ));
        }
        Ok(())
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&root).await;
    result
}

#[cfg(not(windows))]
fn swap(staged: &Path, exe: &Path) -> std::io::Result<()> {
    std::fs::rename(staged, exe)
}

#[cfg(windows)]
fn swap(staged: &Path, exe: &Path) -> std::io::Result<()> {
    let mut old = old_path(exe);
    if old.exists() && std::fs::remove_file(&old).is_err() {
        old = exe.with_file_name(format!("{}.old-{}", file_name(exe), std::process::id()));
    }
    if exe.exists() {
        std::fs::rename(exe, &old)?;
    }
    if let Err(e) = std::fs::rename(staged, exe) {
        if old.exists() {
            let _ = std::fs::rename(&old, exe);
        }
        return Err(e);
    }
    Ok(())
}

/// Writes `binary` next to `exe` (same permissions), checks that it runs and reports `version`, then puts it in
/// place of `exe`.
#[cfg_attr(not(all(test, feature = "upstream-fixtures")), allow(dead_code))]
pub async fn replace(exe: &Path, binary: &[u8], version: &AppVersion) -> Result<(), UpgradeError> {
    let staged = staging_path(exe);
    let retry = "Run opencode-rs upgrade again.";
    let write = async {
        tokio::fs::write(&staged, binary).await?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = tokio::fs::metadata(exe)
                .await
                .map(|m| m.permissions().mode())
                .unwrap_or(0o755)
                | 0o100;
            tokio::fs::set_permissions(&staged, std::fs::Permissions::from_mode(mode & 0o7777))
                .await?;
        }
        Ok::<(), std::io::Error>(())
    };
    if let Err(e) = write.await {
        let _ = tokio::fs::remove_file(&staged).await;
        return Err(UpgradeError::new(
            format!("Could not write {}", staged.display()),
            e.to_string(),
            retry,
        ));
    }
    if let Err(e) = sanity_check(&staged, version).await {
        let _ = tokio::fs::remove_file(&staged).await;
        return Err(UpgradeError::new(
            format!("The downloaded opencode-rs {version} does not run on this system"),
            format!("{e}. Nothing was replaced."),
            format!("Download a build from {RELEASES}, or build opencode-rs from source."),
        ));
    }
    if let Err(e) = swap(&staged, exe) {
        let _ = tokio::fs::remove_file(&staged).await;
        return Err(UpgradeError::new(
            format!("Could not replace {}", exe.display()),
            e.to_string(),
            retry,
        ));
    }
    Ok(())
}

/// Transactionally stages, validates, backs up, and installs all three required
/// executables (`opencode-rs` and both Bun workers) extracted from an archive.
pub async fn install_bundle(
    exe: &Path,
    files: &[(String, Vec<u8>)],
    platform: &str,
    version: &AppVersion,
    #[cfg(test)] fail_at: Option<FailPoint>,
) -> Result<(), UpgradeError> {
    let dir = exe.parent().unwrap_or(Path::new("."));
    let required = required_executables(platform);
    // Verify all three required executables are present and non-empty before staging anything.
    let mut payload: Vec<(String, &[u8])> = Vec::with_capacity(required.len());
    for req_name in &required {
        let Some((_, data)) = files.iter().find(|(f, _)| f == req_name) else {
            return Err(UpgradeError::new(
                format!("Incomplete release archive for opencode-rs {version}"),
                format!(
                    "Required executable {req_name} is missing from the archive. Nothing was installed."
                ),
                format!("Download a complete release from {RELEASES}."),
            ));
        };
        if data.is_empty() {
            return Err(UpgradeError::new(
                format!("Corrupt release archive for opencode-rs {version}"),
                format!("Required executable {req_name} is empty. Nothing was installed."),
                format!("Download a complete release from {RELEASES}."),
            ));
        }
        payload.push((req_name.clone(), data.as_slice()));
    }

    let txn_id = format!("{}-{:08x}", std::process::id(), rand::random::<u32>());
    let stage_dir_name = format!("{STAGE_PREFIX}{txn_id}");
    let backup_dir_name = format!("{BACKUP_PREFIX}{txn_id}");
    let stage_dir = dir.join(&stage_dir_name);
    let backup_dir = dir.join(&backup_dir_name);
    let retry = "Run opencode-rs upgrade again.";

    // 1. Stage all executables in a dedicated directory on the same filesystem.
    if let Err(e) = std::fs::create_dir(&stage_dir) {
        return Err(UpgradeError::new(
            format!("Could not create staging directory {}", stage_dir.display()),
            e.to_string(),
            retry,
        ));
    }
    let stage_res = async {
        for (name, bytes) in &payload {
            let dest = stage_dir.join(name);
            tokio::fs::write(&dest, bytes).await?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let existing = dir.join(name);
                let mode = tokio::fs::metadata(&existing)
                    .await
                    .map(|m| m.permissions().mode())
                    .unwrap_or(0o755)
                    | 0o100;
                tokio::fs::set_permissions(&dest, std::fs::Permissions::from_mode(mode & 0o7777))
                    .await?;
            }
            if let Ok(f) = std::fs::File::open(&dest) {
                let _ = f.sync_all();
            }
        }
        Ok::<(), std::io::Error>(())
    }
    .await;
    if let Err(e) = stage_res {
        let _ = std::fs::remove_dir_all(&stage_dir);
        return Err(UpgradeError::new(
            format!("Could not stage opencode-rs {version}"),
            format!("{e}. Nothing was replaced."),
            retry,
        ));
    }

    #[cfg(test)]
    if fail_at == Some(FailPoint::AfterStage) {
        let _ = std::fs::remove_dir_all(&stage_dir);
        return Err(UpgradeError::new(
            "Injected failure after staging",
            "Simulated failure before backup. Nothing was replaced.",
            retry,
        ));
    }

    // 2. Validate staged executables before backing up or touching the live install.
    let main_exe_name = required[0].clone();
    if let Err(e) = sanity_check(&stage_dir.join(&main_exe_name), version).await {
        let _ = std::fs::remove_dir_all(&stage_dir);
        return Err(UpgradeError::new(
            format!("The downloaded opencode-rs {version} does not run on this system"),
            format!("{e}. Nothing was replaced."),
            format!("Download a build from {RELEASES}, or build opencode-rs from source."),
        ));
    }
    for worker_name in &required[1..] {
        let wp = stage_dir.join(worker_name);
        let meta = match std::fs::symlink_metadata(&wp) {
            Ok(m) => m,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&stage_dir);
                return Err(UpgradeError::new(
                    format!("Staged worker {worker_name} is invalid"),
                    format!("{e}. Nothing was replaced."),
                    retry,
                ));
            }
        };
        if !meta.file_type().is_file() || meta.len() == 0 {
            let _ = std::fs::remove_dir_all(&stage_dir);
            return Err(UpgradeError::new(
                format!("Staged worker {worker_name} is invalid"),
                "Expected a non-empty regular file. Nothing was replaced.",
                retry,
            ));
        }
    }

    // 3. Back up every existing executable before modifying the live install.
    let txn_files: Vec<TxnFile> = required
        .iter()
        .map(|name| TxnFile {
            name: name.clone(),
            had_previous: dir.join(name).exists(),
        })
        .collect();
    let mut journal = TxnJournal {
        txn_id: txn_id.clone(),
        version: version.to_string(),
        phase: TxnPhase::Staging,
        stage_dir: stage_dir_name.clone(),
        backup_dir: backup_dir_name.clone(),
        files: txn_files.clone(),
    };
    let backup_res = (|| -> std::io::Result<()> {
        write_journal(dir, &journal)?;
        std::fs::create_dir(&backup_dir)?;
        for entry in &txn_files {
            if entry.had_previous {
                let src = dir.join(&entry.name);
                let dst = backup_dir.join(&entry.name);
                std::fs::copy(&src, &dst)?;
                #[cfg(unix)]
                if let Ok(meta) = std::fs::metadata(&src) {
                    std::fs::set_permissions(&dst, meta.permissions())?;
                }
                if let Ok(f) = std::fs::File::open(&dst) {
                    let _ = f.sync_all();
                }
            }
        }
        sync_dir(&backup_dir);
        journal.phase = TxnPhase::BackedUp;
        write_journal(dir, &journal)?;
        Ok(())
    })();
    if let Err(e) = backup_res {
        let _ = std::fs::remove_dir_all(&stage_dir);
        let _ = std::fs::remove_dir_all(&backup_dir);
        let _ = std::fs::remove_file(dir.join(JOURNAL_FILE));
        return Err(UpgradeError::new(
            "Could not back up the current installation",
            format!("{e}. Nothing was replaced."),
            retry,
        ));
    }

    #[cfg(test)]
    if fail_at == Some(FailPoint::AfterBackup) {
        let _ = std::fs::remove_dir_all(&stage_dir);
        let _ = std::fs::remove_dir_all(&backup_dir);
        let _ = std::fs::remove_file(dir.join(JOURNAL_FILE));
        return Err(UpgradeError::new(
            "Injected failure after backup",
            "Simulated failure before swapping. Nothing was replaced.",
            retry,
        ));
    }

    // 4. Advance journal to swapping and replace all three executables.
    journal.phase = TxnPhase::Swapping;
    if let Err(e) = write_journal(dir, &journal) {
        let _ = std::fs::remove_dir_all(&stage_dir);
        let _ = std::fs::remove_dir_all(&backup_dir);
        let _ = std::fs::remove_file(dir.join(JOURNAL_FILE));
        return Err(UpgradeError::new(
            "Could not update upgrade journal",
            format!("{e}. Nothing was replaced."),
            retry,
        ));
    }

    let mut swap_error: Option<String> = None;
    #[cfg_attr(not(test), allow(clippy::unused_enumerate_index))]
    for (_idx, entry) in txn_files.iter().enumerate() {
        #[cfg(test)]
        if fail_at == Some(FailPoint::MidSwap(_idx)) {
            swap_error = Some(format!("injected failure swapping {}", entry.name));
            break;
        }
        let staged = stage_dir.join(&entry.name);
        let target = dir.join(&entry.name);
        if let Err(e) = swap(&staged, &target) {
            swap_error = Some(format!("failed to replace {}: {e}", target.display()));
            break;
        }
    }
    #[cfg(test)]
    if swap_error.is_none() && fail_at == Some(FailPoint::AfterSwap) {
        swap_error = Some("injected failure after swap".to_string());
    }
    sync_dir(dir);

    if let Some(err) = swap_error {
        match restore_from_backup(dir, &journal) {
            Ok(()) => {
                let _ = std::fs::remove_dir_all(&stage_dir);
                let _ = std::fs::remove_dir_all(&backup_dir);
                let _ = std::fs::remove_file(dir.join(JOURNAL_FILE));
                return Err(UpgradeError::new(
                    format!("Could not install opencode-rs {version}"),
                    format!("{err}. The previous installation was rolled back cleanly."),
                    retry,
                ));
            }
            Err(rollback_errs) => {
                return Err(UpgradeError::new(
                    format!("Could not install opencode-rs {version} (rollback incomplete)"),
                    format!(
                        "{err}. Rollback encountered errors: {}. Backup preserved at {}.",
                        rollback_errs.join("; "),
                        backup_dir.display()
                    ),
                    "Restore the backup files manually or run opencode-rs upgrade to retry recovery.",
                ));
            }
        }
    }

    // 4b. Verify the swapped-in CLI runs and reports the target version
    // before committing; roll back if it does not.
    if let Err(e) = sanity_check(&dir.join(&main_exe_name), version).await {
        match restore_from_backup(dir, &journal) {
            Ok(()) => {
                let _ = std::fs::remove_dir_all(&stage_dir);
                let _ = std::fs::remove_dir_all(&backup_dir);
                let _ = std::fs::remove_file(dir.join(JOURNAL_FILE));
                return Err(UpgradeError::new(
                    format!("Could not install opencode-rs {version}"),
                    format!(
                        "Post-install verification failed: {e}. The previous installation was rolled back cleanly."
                    ),
                    retry,
                ));
            }
            Err(rollback_errs) => {
                return Err(UpgradeError::new(
                    format!("Could not install opencode-rs {version} (rollback incomplete)"),
                    format!(
                        "Post-install verification failed: {e}. Rollback encountered errors: {}. Backup preserved at {}.",
                        rollback_errs.join("; "),
                        backup_dir.display()
                    ),
                    "Restore the backup files manually or run opencode-rs upgrade to retry recovery.",
                ));
            }
        }
    }

    // 5. Commit and clean up staging, backup, and journal.
    journal.phase = TxnPhase::Committed;
    let _ = write_journal(dir, &journal);
    let _ = std::fs::remove_dir_all(&stage_dir);
    let _ = std::fs::remove_dir_all(&backup_dir);
    let _ = std::fs::remove_file(dir.join(JOURNAL_FILE));
    sync_dir(dir);
    Ok(())
}

/// Full production install: acquire lock, recover any interrupted upgrade,
/// check writability, download + verify signature + manifest + checksums,
/// extract all three executables, and install transactionally.
#[cfg_attr(not(all(test, feature = "upstream-fixtures")), allow(dead_code))]
pub async fn install(
    global: &Global,
    release: &Release,
    platform: &str,
    exe: &Path,
) -> Result<(), UpgradeError> {
    let trusted_key = super::trusted_release_key()?;
    install_with_options(
        global,
        release,
        platform,
        exe,
        &trusted_key,
        None,
        &|_| {},
        &AtomicBool::new(false),
    )
    .await
}

/// Dependency-injected install helper for tests and callers supplying an explicit
/// verified Ed25519 public key (never optional, never unsigned).
#[allow(dead_code)]
pub async fn install_with_key(
    global: &Global,
    release: &Release,
    platform: &str,
    exe: &Path,
    trusted_key: &[u8; 32],
    token: Option<&str>,
) -> Result<(), UpgradeError> {
    install_with_options(
        global,
        release,
        platform,
        exe,
        trusted_key,
        token,
        &|_| {},
        &AtomicBool::new(false),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn install_with_options(
    global: &Global,
    release: &Release,
    platform: &str,
    exe: &Path,
    trusted_key: &[u8; 32],
    token: Option<&str>,
    progress: &(dyn Fn(Progress) + Send + Sync),
    cancel: &AtomicBool,
) -> Result<(), UpgradeError> {
    let opts = oc_util::flock::Options {
        timeout: Duration::from_secs(15 * 60),
        ..Default::default()
    };
    let lease = oc_util::flock::acquire(&global.locks(), "cli-upgrade", opts)
        .await
        .map_err(|e| {
            UpgradeError::new(
                "Could not prepare the opencode-rs upgrade",
                e.to_string(),
                "Another upgrade may be running. Wait for it to finish and try again.",
            )
        })?;
    let result = async {
        check_writable(exe, &release.page)?;
        let install_dir = exe.parent().unwrap_or(Path::new("."));
        recover_interrupted(install_dir)?;
        remove_stale_staging(exe);
        let archive =
            download_verified(release, platform, trusted_key, token, progress, cancel).await?;
        let files = extract_all(&archive, &release.tag, platform).map_err(|e| {
            UpgradeError::new(
                format!(
                    "Invalid release archive for opencode-rs {}",
                    release.version
                ),
                format!("{e}. Nothing was installed."),
                format!(
                    "Download a release from {} or report the issue.",
                    release.page
                ),
            )
        })?;
        install_bundle(
            exe,
            &files,
            platform,
            &release.version,
            #[cfg(test)]
            None,
        )
        .await
    }
    .await;
    let _ = lease.release();
    result
}
