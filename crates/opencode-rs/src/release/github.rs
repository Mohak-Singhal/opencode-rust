//! Looking up releases with the GitHub API.

use std::time::Duration;

use serde_json::Value;

use super::error::{UpgradeError, error_detail};
use super::version::Version;
use super::{RELEASES, Source};

#[derive(Clone, Debug, PartialEq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    /// GitHub's `digest` (`sha256:<hex>`), when it reports one.
    pub digest: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub tag: String,
    pub version: Version,
    /// The release page (`html_url`).
    pub page: String,
    pub assets: Vec<Asset>,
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
        let header = |k: &str| {
            res.headers()
                .get(k)
                .and_then(|v| v.to_str().ok())
                .map(String::from)
        };
        let limited = status.as_u16() == 429
            || (status.as_u16() == 403 && header("x-ratelimit-remaining").as_deref() == Some("0"));
        if limited {
            let reset = header("x-ratelimit-reset")
                .and_then(|r| r.parse::<i64>().ok())
                .and_then(|r| chrono::DateTime::from_timestamp(r, 0))
                .map(|t| format!(" until {}", t.with_timezone(&chrono::Local).format("%H:%M")))
                .unwrap_or_default();
            return Err(UpgradeError::new(
                "GitHub API rate limit reached",
                format!(
                    "GitHub refuses more release lookups from this address{reset} (HTTP {}).",
                    status.as_u16()
                ),
                "Wait for the limit to reset, or set GITHUB_TOKEN to a GitHub token, then run opencode-rs upgrade again.",
            ));
        }
        if status.as_u16() == 404 {
            return Err(match target {
                None => UpgradeError::new(
                    "No opencode-rs release found",
                    "sphinxid/opencode-rs has no published release yet.",
                    format!("Check {RELEASES}, or build opencode-rs from source."),
                ),
                Some(t) => UpgradeError::new(
                    format!("opencode-rs {} was not found", tag_of(t)),
                    format!(
                        "There is no release tagged {} in sphinxid/opencode-rs.",
                        tag_of(t)
                    ),
                    format!(
                        "Check the versions at {RELEASES}, then run opencode-rs upgrade again."
                    ),
                ),
            });
        }
        return Err(UpgradeError::new(
            CHECK_TITLE,
            format!("The GitHub API returned HTTP {}.", status.as_u16()),
            RETRY_LATER,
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

/// The fields of a GitHub release object that the upgrade uses.
pub fn parse_release(body: &Value) -> Result<Release, String> {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(String::from);
    let tag = s(body, "tag_name").ok_or("The release has no tag.")?;
    let version =
        Version::parse(&tag).ok_or_else(|| format!("The release tag {tag} is not a version."))?;
    let assets = body
        .get("assets")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    Some(Asset {
                        name: s(x, "name")?,
                        url: s(x, "browser_download_url")?,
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
    })
}
