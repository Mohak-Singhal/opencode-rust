//! opencode-rs's own releases on GitHub: `opencode-rs upgrade` and the update notice (upstream `services/updater.ts`,
//! `updater-action.ts`).
//!
//! Upstream upgrades through its install method (the curl installer, npm, Homebrew or WinGet) and asks
//! `opencode.ai/update` for the latest version. opencode-rs ships only as release archives on GitHub
//! (`.github/workflows/release.yml`), so it looks the release up with the GitHub API, downloads the archive for
//! this platform, checks it against the release's `SHA256SUMS`, runs the new binary once (`--version`, in empty
//! directories) and then replaces its own executable:
//!
//! - Unix: the new binary is written next to the real path of the executable with the same permissions and
//!   renamed over it. A running process keeps the old inode, so a running TUI or service is not disturbed.
//! - Windows: a running executable cannot be replaced, but it can be renamed, so `opencode-rs.exe` becomes `opencode-rs.exe.old`
//!   and the new file takes its name. The `.old` file is removed on the next upgrade or start.
//!
//! The update check behind the notice runs at most once a day (the result is kept in
//! `<cache>/opencode-rs-update.json`) and follows upstream's policy: `OPENCODE_DISABLE_AUTOUPDATE`, then the `update` /
//! `autoupdate` setting of the global config (default `notify`; `auto` installs, but unlike `opencode-rs upgrade` never
//! restarts the background service). A local build (one not made from a release tag) never checks, as upstream's
//! `local` channel doesn't, and only a newer release counts (upstream offers any other version).

use std::path::PathBuf;
use std::time::Duration;

mod archive;
mod check;
mod error;
mod github;
mod replace;
mod version;

pub use archive::{PLATFORM, unsupported_platform};
#[cfg(all(test, feature = "upstream-fixtures"))]
pub use check::apply;
pub use check::{Outcome, apply_with_progress, check, disabled_by_env, run};
pub use error::UpgradeError;
pub use github::{Channel, fetch, fetch_latest};
#[cfg(all(test, feature = "upstream-fixtures"))]
pub use replace::install;
pub use replace::{check_writable, cleanup_old, executable, install_with_options};
#[cfg(all(test, feature = "upstream-fixtures"))]
pub use version::Version;
pub use version::{AppVersion, Installed};

/// Compute the 8-byte key identifier (`SHA-256(pubkey)[0..8]`) carried at the
/// start of `SHA256SUMS.sig`.
pub fn release_key_id(pubkey: &[u8; 32]) -> [u8; 8] {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(pubkey);
    digest[..8].try_into().expect("8-byte slice from SHA-256")
}

/// Parse and validate a hex-encoded 32-byte Ed25519 release public key.
/// Rejects empty, malformed, wrong-length, or invalid curve-point keys.
pub fn parse_release_key(encoded: &str) -> Result<[u8; 32], UpgradeError> {
    if encoded.is_empty() {
        return Err(UpgradeError::new(
            "Updates are unavailable for this build",
            "OPENCODE_RS_RELEASE_PUBKEY is empty.",
            "Install an official signed build, or rebuild with a valid 64-character hex Ed25519 public key.",
        ));
    }
    if encoded.len() != 64 || !encoded.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(UpgradeError::new(
            "Updates are unavailable for this build",
            format!(
                "OPENCODE_RS_RELEASE_PUBKEY must be exactly 64 hexadecimal characters (got {}).",
                encoded.len()
            ),
            "Rebuild with a valid Ed25519 public key.",
        ));
    }
    let bytes = hex::decode(encoded).map_err(|e| {
        UpgradeError::new(
            "Updates are unavailable for this build",
            format!("OPENCODE_RS_RELEASE_PUBKEY must be 64 hexadecimal characters: {e}"),
            "Rebuild with a valid Ed25519 public key.",
        )
    })?;
    let arr: [u8; 32] = bytes.try_into().map_err(|v: Vec<u8>| {
        UpgradeError::new(
            "Updates are unavailable for this build",
            format!(
                "OPENCODE_RS_RELEASE_PUBKEY decoded to {} bytes; expected 32.",
                v.len()
            ),
            "Rebuild with a valid 32-byte Ed25519 public key.",
        )
    })?;
    ed25519_dalek::VerifyingKey::from_bytes(&arr).map_err(|e| {
        UpgradeError::new(
            "Updates are unavailable for this build",
            format!("OPENCODE_RS_RELEASE_PUBKEY is not a valid Ed25519 verifying key: {e}"),
            "Rebuild with a valid Ed25519 public key.",
        )
    })?;
    Ok(arr)
}

/// Read the trusted Ed25519 release verification key from **build-time**
/// configuration only (`option_env!("OPENCODE_RS_RELEASE_PUBKEY")`). Runtime
/// environment variables cannot override or replace the pinned production key.
pub fn trusted_release_key() -> Result<[u8; 32], UpgradeError> {
    let encoded = option_env!("OPENCODE_RS_RELEASE_PUBKEY").ok_or_else(|| {
        UpgradeError::new(
            "Updates are unavailable for this build",
            "No trusted release signing key was configured at build time.",
            "Install an official signed build, or build with OPENCODE_RS_RELEASE_PUBKEY set.",
        )
    })?;
    parse_release_key(encoded)
}

/// The GitHub API base of opencode-rs's repository.
pub const API: &str = "https://api.github.com/repos/Mohak-Singhal/opencode-rust";
/// The releases page, for manual downloads.
pub const RELEASES: &str = "https://github.com/Mohak-Singhal/opencode-rust/releases";
/// Test only: a GitHub API base (`…/repos/<owner>/<repo>`) to use instead of [`API`]. The GitHub token is never
/// sent to it.
pub const API_OVERRIDE: &str = "OPENCODE_RS_TEST_RELEASES_API";
/// Test only, honoured only together with [`API_OVERRIDE`]: the opencode-rs build to report instead of [`crate::BUILD`]
/// (empty: no build version).
pub const BUILD_OVERRIDE: &str = "OPENCODE_RS_TEST_BUILD_VERSION";

/// How long a successful check is reused.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// How long a failed check waits before trying again.
pub const RETRY_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// Where releases come from and what is installed: [`API`] and [`crate::BUILD`], or the test overrides.
#[derive(Clone, Debug)]
pub struct Source {
    /// The GitHub API base of the repository.
    pub api: String,
    /// Sent as a bearer token (`GITHUB_TOKEN` / `GH_TOKEN`, real API only).
    pub token: Option<String>,
    pub installed: Installed,
    /// `OPENCODE_DISABLE_AUTOUPDATE` is set: no background check.
    pub disabled: bool,
    /// The executable to replace (`None`: the running one).
    pub exe: Option<PathBuf>,
}

impl Source {
    pub fn from_env() -> Source {
        let disabled = disabled_by_env();
        let api = std::env::var(API_OVERRIDE).ok().filter(|v| !v.is_empty());
        let installed = match (&api, std::env::var(BUILD_OVERRIDE)) {
            (Some(_), Ok(build)) => Installed::from_build(Some(&build)),
            _ => Installed::from_build(crate::BUILD),
        };
        let token = match api {
            Some(_) => None,
            None => ["GITHUB_TOKEN", "GH_TOKEN"]
                .iter()
                .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty())),
        };
        let api = api
            .unwrap_or_else(|| API.to_string())
            .trim_end_matches('/')
            .to_string();
        Source {
            api,
            token,
            installed,
            disabled,
            exe: None,
        }
    }

    /// The executable an upgrade replaces.
    pub fn executable(&self) -> Result<PathBuf, UpgradeError> {
        match &self.exe {
            Some(p) => Ok(p.clone()),
            None => executable(),
        }
    }
}

#[cfg(test)]
mod security_tests;
#[cfg(all(test, feature = "upstream-fixtures"))]
mod tests;
