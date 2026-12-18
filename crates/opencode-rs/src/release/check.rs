//! The update check (`updater.run`, `check`, `apply`): the daily cached lookup, the notice and
//! installing an update.

use std::path::{Path, PathBuf};
use std::time::Duration;

use oc_config::schema::UpdatePolicy;
use oc_util::Global;
use serde::{Deserialize, Serialize};

use super::archive::{PLATFORM, Progress, unsupported_platform};
use super::error::UpgradeError;
use super::github::{Channel, fetch, fetch_latest};
use super::replace::install_with_options;
use super::version::{AppVersion, Installed};
use super::{CHECK_INTERVAL, RETRY_INTERVAL, Source};

/// `OPENCODE_DISABLE_AUTOUPDATE` is `1` or `true`.
pub fn disabled_by_env() -> bool {
    std::env::var("OPENCODE_DISABLE_AUTOUPDATE")
        .is_ok_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true"))
}

/// `<cache>/opencode-rs-update.json`: when the latest release was last looked up and what it was.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CheckCache {
    /// Milliseconds since the epoch.
    pub checked: i64,
    /// The latest release tag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<String>,
    /// The last lookup failed (tried again after [`RETRY_INTERVAL`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub failed: bool,
}

pub fn cache_file(global: &Global) -> PathBuf {
    global.cache.join("opencode-rs-update.json")
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

impl CheckCache {
    pub fn read(file: &Path) -> Option<CheckCache> {
        serde_json::from_str(&std::fs::read_to_string(file).ok()?).ok()
    }

    pub(super) fn write(&self, file: &Path) {
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = file.with_extension(format!("json.{}.tmp", std::process::id()));
        if std::fs::write(&tmp, serde_json::to_string(self).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, file);
        }
    }

    /// Whether a lookup at `now` (ms) can reuse this result.
    pub fn fresh(&self, now: i64) -> bool {
        let age = now - self.checked;
        let limit = if self.failed {
            RETRY_INTERVAL
        } else {
            CHECK_INTERVAL
        };
        age >= 0 && (age as u128) < limit.as_millis()
    }
}

/// The latest release version, looked up at most once a day.
pub async fn latest_cached(global: &Global, source: &Source) -> Option<AppVersion> {
    let file = cache_file(global);
    let cached = CheckCache::read(&file);
    let now = now_ms();
    if let Some(c) = cached.as_ref().filter(|c| c.fresh(now)) {
        return c.latest.as_deref().and_then(AppVersion::parse);
    }
    match fetch(source, None, Duration::from_secs(10)).await {
        Ok(release) => {
            CheckCache {
                checked: now,
                latest: Some(release.tag),
                failed: false,
            }
            .write(&file);
            Some(release.version)
        }
        Err(e) => {
            tracing::warn!(error = %e.title, detail = %e.detail, "update check failed");
            let latest = cached.and_then(|c| c.latest);
            CheckCache {
                checked: now,
                latest: latest.clone(),
                failed: true,
            }
            .write(&file);
            latest.as_deref().and_then(AppVersion::parse)
        }
    }
}

/// An update the check found.
#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub policy: UpdatePolicy,
    pub version: AppVersion,
}

/// `inspect()`: is a newer release out, and what does the policy say to do with it?
pub async fn inspect(global: &Global, source: &Source) -> Option<Notice> {
    if source.disabled {
        tracing::info!(reason = "disabled", "update check skipped");
        return None;
    }
    let Installed::Release {
        version: current, ..
    } = &source.installed
    else {
        tracing::info!(reason = "local-build", "update check skipped");
        return None;
    };
    let policy = oc_config::policy::read_update_policy(&global.config);
    if policy == UpdatePolicy::Disable {
        tracing::info!(reason = "policy-disabled", "update check skipped");
        return None;
    }
    let latest = latest_cached(global, source).await?;
    tracing::info!(current = %current, latest = %latest, "update check");
    if latest <= *current {
        return None;
    }
    tracing::info!(current = %current, latest = %latest, policy = policy.as_str(), "opencode-rs update available");
    Some(Notice {
        policy,
        version: latest,
    })
}

/// `RunResult` / `CheckResult` of upstream's updater.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Available(String),
    AvailableWithNotes {
        version: String,
        notes: Option<String>,
    },
    Installed(String),
    Unavailable(String),
}

/// `updater.run(onInstall)`: notifies about a newer release, or installs it when the policy is `auto`. Never
/// fails; problems are logged.
pub async fn run(
    global: &Global,
    source: &Source,
    on_install: impl FnOnce(&str),
) -> Option<Outcome> {
    let notice = inspect(global, source).await?;
    let version = notice.version.to_string();
    if notice.policy != UpdatePolicy::Auto {
        return Some(Outcome::Available(version));
    }
    on_install(&version);
    match apply(global, source, &version).await {
        Ok(()) => Some(Outcome::Installed(version)),
        Err(e) => {
            tracing::warn!(error = %e.title, detail = %e.detail, "update failed");
            None
        }
    }
}

pub const LOCAL_BUILD: &str = "This opencode-rs is a local build, not a release. Run opencode-rs upgrade to replace it with the latest release.";

/// `updater.check()` (the TUI's `/update`): looks the latest release up now on the stable channel.
pub async fn check(source: &Source) -> Result<Option<Outcome>, UpgradeError> {
    check_channel(source, Channel::Stable).await
}

/// Looks the latest release up on `channel`, returning release notes when available.
pub async fn check_channel(
    source: &Source,
    channel: Channel,
) -> Result<Option<Outcome>, UpgradeError> {
    let Installed::Release {
        version: current, ..
    } = &source.installed
    else {
        return Ok(Some(Outcome::Unavailable(LOCAL_BUILD.into())));
    };
    if PLATFORM.is_none() {
        return Ok(Some(Outcome::Unavailable(unsupported_platform().detail)));
    }
    let release = fetch_latest(source, channel, Duration::from_secs(10)).await?;
    Ok(
        (release.version > *current).then(|| Outcome::AvailableWithNotes {
            version: release.version.to_string(),
            notes: release.body,
        }),
    )
}

/// `updater.apply(version)`: installs `version` over this executable and its workers.
/// The background service is left alone (it may be running this client's session); it uses the new version once restarted.
pub async fn apply(global: &Global, source: &Source, version: &str) -> Result<(), UpgradeError> {
    apply_with_progress(
        global,
        source,
        version,
        &|_| {},
        &std::sync::atomic::AtomicBool::new(false),
    )
    .await
}

/// `updater.apply(version)` with download progress and cancellation hooks for the TUI.
pub async fn apply_with_progress(
    global: &Global,
    source: &Source,
    version: &str,
    progress: &(dyn Fn(Progress) + Send + Sync),
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<(), UpgradeError> {
    let platform = PLATFORM.ok_or_else(unsupported_platform)?;
    let exe = source.executable()?;
    let release = fetch(source, Some(version), Duration::from_secs(10)).await?;
    let trusted_key = super::trusted_release_key()?;
    install_with_options(
        global,
        &release,
        platform,
        &exe,
        &trusted_key,
        source.token.as_deref(),
        progress,
        cancel,
    )
    .await?;
    tracing::info!(to = %release.version, "updated opencode-rs");
    Ok(())
}
