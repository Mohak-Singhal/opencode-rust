//! Looking up releases with the GitHub API.

use std::time::Duration;

use serde_json::Value;

use super::error::{UpgradeError, error_detail};
use super::version::AppVersion;
use super::{RELEASES, Source};

/// Which releases an update lookup may select.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Channel {
    /// Only stable releases (GitHub's `/releases/latest`, which excludes
    /// prereleases and drafts).
    #[default]
    Stable,
    /// The newest non-draft release, including prereleases.
    Prerelease,
}

impl Channel {
    pub fn parse(s: &str) -> Option<Channel> {
        match s {
            "stable" => Some(Channel::Stable),
            "prerelease" | "pre" | "beta" => Some(Channel::Prerelease),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Channel::Stable => "stable",
            Channel::Prerelease => "prerelease",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Asset {
    pub name: String,
    /// Public browser download URL (`browser_download_url`).
    pub url: String,
    /// GitHub API asset URL (`url`), used with `Accept: application/octet-stream`
    /// and `Authorization: Bearer <token>` for private repositories.
    pub api_url: Option<String>,
    /// GitHub's `digest` (`sha256:<hex>`), when it reports one.
    pub digest: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub tag: String,
    pub version: AppVersion,
    /// The release page (`html_url`).
    pub page: String,
    pub assets: Vec<Asset>,
    /// GitHub marked this release as a prerelease.
    pub prerelease: bool,
    /// Release notes (the release `body`), when present.
    pub body: Option<String>,
}

impl Release {
    pub fn asset(&self, name: &str) -> Option<&Asset> {
        self.assets.iter().find(|a| a.name == name)
    }
}

fn user_agent() -> String {
    format!(
        "opencode-rs/{} (opencode {})",
        crate::BUILD.unwrap_or("local"),
        oc_util::version::VERSION
    )
}

pub(super) fn client() -> reqwest::Client {
    oc_util::http::client_builder()
        .user_agent(user_agent())
        .connect_timeout(Duration::from_secs(10))
        .build()
        .unwrap_or_default()
}

/// The tag a `target` names (`1.2.3` or `v1.2.3`): `v1.2.3`.
pub fn tag_of(target: &str) -> String {
    format!("v{}", target.trim().trim_start_matches('v'))
}

pub(super) const RETRY_NETWORK: &str = "Check your network, then run opencode-rs upgrade again.";
const RETRY_LATER: &str = "Try again in a few minutes.";
pub(super) const CHECK_TITLE: &str = "Could not check for opencode-rs updates";

fn http_error(
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
    target: Option<&str>,
    authenticated: bool,
) -> UpgradeError {
    let header = |k: &str| {
        headers
            .get(k)
            .and_then(|v| v.to_str().ok())
            .map(String::from)
    };
    let code = status.as_u16();
    let limited =
        code == 429 || (code == 403 && header("x-ratelimit-remaining").as_deref() == Some("0"));
    if limited {
        let reset = header("x-ratelimit-reset")
            .and_then(|r| r.parse::<i64>().ok())
            .and_then(|r| chrono::DateTime::from_timestamp(r, 0))
            .map(|t| format!(" until {}", t.with_timezone(&chrono::Local).format("%H:%M")))
            .unwrap_or_default();
        return UpgradeError::new(
            "GitHub API rate limit reached",
            format!("GitHub refuses more release lookups from this address{reset} (HTTP {code})."),
            "Wait for the limit to reset, or set GITHUB_TOKEN to a GitHub token, then run opencode-rs upgrade again.",
        );
    }
    if code == 401 {
        return UpgradeError::new(
            "GitHub authentication failed",
            "The GitHub token was rejected (HTTP 401: invalid or expired).".to_string(),
            "Refresh or unset GITHUB_TOKEN / GH_TOKEN, then run opencode-rs upgrade again.",
        );
    }
    if code == 403 {
        let detail = if authenticated {
            "The GitHub API returned HTTP 403 (insufficient permissions for this repository)."
                .to_string()
        } else {
            format!("The GitHub API returned HTTP {code}.")
        };
        let retry = if authenticated {
            "Ensure GITHUB_TOKEN / GH_TOKEN has read access to repository contents and releases."
        } else {
            RETRY_LATER
        };
        return UpgradeError::new(CHECK_TITLE, detail, retry);
    }
    if code == 404 {
        return match target {
            None => UpgradeError::new(
                "No opencode-rs release found",
                if authenticated {
                    "Mohak-Singhal/opencode-rust has no published release yet (or the token lacks access)."
                } else {
                    "Mohak-Singhal/opencode-rust has no published release yet."
                },
                format!("Check {RELEASES}, or build opencode-rs from source."),
            ),
            Some(t) => UpgradeError::new(
                format!("opencode-rs {} was not found", tag_of(t)),
                format!(
                    "There is no release tagged {} in Mohak-Singhal/opencode-rust.",
                    tag_of(t)
                ),
                format!("Check the versions at {RELEASES}, then run opencode-rs upgrade again."),
            ),
        };
    }
    UpgradeError::new(
        CHECK_TITLE,
        format!("The GitHub API returned HTTP {code}."),
        RETRY_LATER,
    )
}

/// The latest release, or the release tagged `target`.
pub async fn fetch(
    source: &Source,
    target: Option<&str>,
    timeout: Duration,
) -> Result<Release, UpgradeError> {
    let base = &source.api;
    let url = match target {
        None => format!("{base}/releases/latest"),
        Some(t) => format!("{base}/releases/tags/{}", tag_of(t)),
    };
    let mut req = client()
        .get(&url)
        .header("accept", "application/vnd.github+json")
        .header("x-github-api-version", "2022-11-28")
        .timeout(timeout);
    if let Some(t) = &source.token {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    let res = req
        .send()
        .await
        .map_err(|e| UpgradeError::new(CHECK_TITLE, error_detail(&e), RETRY_NETWORK))?;
    let status = res.status();
    if !status.is_success() {
        return Err(http_error(
            status,
            res.headers(),
            target,
            source.token.is_some(),
        ));
    }
    let read_error = |detail: String| {
        UpgradeError::new(
            "Could not read the opencode-rs release information",
            detail,
            RETRY_LATER,
        )
    };
    let body: Value = res.json().await.map_err(|e| read_error(error_detail(&e)))?;
    parse_release(&body).map_err(read_error)
}

/// The newest release the channel allows: stable via `/releases/latest`,
/// prerelease via the newest non-draft entry of `/releases`.
pub async fn fetch_latest(
    source: &Source,
    channel: Channel,
    timeout: Duration,
) -> Result<Release, UpgradeError> {
    if channel == Channel::Stable {
        return fetch(source, None, timeout).await;
    }
    let url = format!("{}/releases?per_page=30", source.api);
    let mut req = client()
        .get(&url)
        .header("accept", "application/vnd.github+json")
        .header("x-github-api-version", "2022-11-28")
        .timeout(timeout);
    if let Some(t) = &source.token {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    let res = req
        .send()
        .await
        .map_err(|e| UpgradeError::new(CHECK_TITLE, error_detail(&e), RETRY_NETWORK))?;
    if !res.status().is_success() {
        return Err(http_error(
            res.status(),
            res.headers(),
            None,
            source.token.is_some(),
        ));
    }
    let list: Value = res
        .json()
        .await
        .map_err(|e| UpgradeError::new(CHECK_TITLE, error_detail(&e), RETRY_LATER))?;
    let items = list.as_array().cloned().unwrap_or_default();
    for item in &items {
        if item.get("draft").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        if let Ok(release) = parse_release(item) {
            return Ok(release);
        }
    }
    Err(UpgradeError::new(
        "No opencode-rs prerelease found",
        format!("{RELEASES} has no non-draft prerelease to offer."),
        format!("Check {RELEASES}, or run opencode-rs upgrade without --channel."),
    ))
}

/// The fields of a GitHub release object that the upgrade uses.
pub fn parse_release(body: &Value) -> Result<Release, String> {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(String::from);
    let tag = s(body, "tag_name").ok_or("The release has no tag.")?;
    let version = AppVersion::parse(&tag)
        .ok_or_else(|| format!("The release tag {tag} is not a version."))?;
    let assets = body
        .get("assets")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    Some(Asset {
                        name: s(x, "name")?,
                        url: s(x, "browser_download_url")?,
                        api_url: s(x, "url"),
                        digest: s(x, "digest"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Release {
        page: s(body, "html_url").unwrap_or_else(|| format!("{RELEASES}/tag/{tag}")),
        tag,
        version,
        assets,
        prerelease: body
            .get("prerelease")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        body: s(body, "body")
            .map(|b| b.trim().to_string())
            .filter(|b| !b.is_empty()),
    })
}
