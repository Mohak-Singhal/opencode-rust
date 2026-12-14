//! Replacing the running executable with a downloaded, sanity-checked binary.

use std::path::{Path, PathBuf};
use std::time::Duration;

use oc_util::Global;

use super::archive::download;
use super::error::UpgradeError;
use super::github::Release;
use super::version::Version;
use super::{CHECK_INTERVAL, RELEASES};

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

/// Removes executables that earlier Windows upgrades moved aside (`opencode-rs.exe.old`, `opencode-rs.exe.old-<pid>`). They
/// stay while a process still runs from them. Does nothing elsewhere.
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

/// The staging file next to `exe`.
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

/// Removes staged binaries an interrupted upgrade left next to `exe` (older than a day, so never one that another
/// upgrade is still checking).
fn remove_stale_staging(exe: &Path) {
    let (Some(dir), Some(staged)) = (
        exe.parent(),
        staging_path(exe)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned()),
    ) else {
        return;
    };
    let prefix = staged
        .trim_end_matches(".exe")
        .trim_end_matches(|c: char| c.is_ascii_digit())
        .to_string();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > CHECK_INTERVAL);
        if name.starts_with(&prefix) && old {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Runs `bin --version` with empty home, config, data, state and cache directories and checks that it reports
/// `version`.
async fn sanity_check(bin: &Path, version: &Version) -> Result<(), String> {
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
        if !stdout.contains(&format!("opencode-rs v{version}+")) {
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
        // Still in use by a process started from it before the last upgrade.
        old = exe.with_file_name(format!("{}.old-{}", file_name(exe), std::process::id()));
    }
    std::fs::rename(exe, &old)?;
    if let Err(e) = std::fs::rename(staged, exe) {
        let _ = std::fs::rename(&old, exe);
        return Err(e);
    }
    Ok(())
}

/// Writes `binary` next to `exe` (same permissions), checks that it runs and reports `version`, then puts it in
/// place of `exe`.
pub async fn replace(exe: &Path, binary: &[u8], version: &Version) -> Result<(), UpgradeError> {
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

/// The whole install: one upgrade at a time (`cli-upgrade` lock), download, verify, check and replace `exe`.
pub async fn install(
    global: &Global,
    release: &Release,
    platform: &str,
    exe: &Path,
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
                "Fix the issue above, then run opencode-rs upgrade again.",
            )
        })?;
    let result = async {
        check_writable(exe, &release.page)?;
        remove_stale_staging(exe);
        let binary = download(release, platform).await?;
        replace(exe, &binary, &release.version).await
    }
    .await;
    let _ = lease.release();
    result
}
