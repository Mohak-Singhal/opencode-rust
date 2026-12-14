//! Loading and downloading the Console workspace skills.

use super::error::LoadError;
use super::fetch::{workspace, workspace_key};
use super::snapshot::{ConsoleSkill, SkillRef, skills};
use super::sso::{URI_COMPONENT, normalize_server};
use super::{SKILL_TIMEOUT, load};
use crate::shared_cache;
use crate::shared_cache::SharedCache;
use oc_ai::credentials::CredentialValue;
use oc_ai::credentials::flows::console::{credential_headers, server_url};
use oc_ai::credentials::integration::{ConnectionInfo, Integrations};
use serde_json::{Value, json};
use std::sync::Arc;

/// `loadSkills`: downloads the listed skills (at most 8 at a time), each shared by every location through the cache
/// until its version changes. A failed download keeps the last copy that loaded, or skips the skill; `None` when the
/// connection's credential cannot be resolved (the current skills stay).
pub async fn load_skills(
    integrations: &Integrations,
    connection: &ConnectionInfo,
    listed: &[SkillRef],
) -> Option<Vec<ConsoleSkill>> {
    load_skills_with(&shared_cache::GLOBAL, integrations, connection, listed).await
}

/// [`load_skills`] through `cache`.
pub async fn load_skills_with(
    cache: &Arc<SharedCache>,
    integrations: &Integrations,
    connection: &ConnectionInfo,
    listed: &[SkillRef],
) -> Option<Vec<ConsoleSkill>> {
    use futures::StreamExt;
    if listed.is_empty() {
        return Some(vec![]);
    }
    let credential = match integrations.resolve(connection).await {
        Ok(Some(c)) if !matches!(c, CredentialValue::External { .. }) => c,
        Ok(_) => return Some(vec![]),
        Err(cause) => {
            tracing::warn!(%cause, "failed to load Console skills");
            return None;
        }
    };
    let server = match oc_tools::websearch::normalize_server(&server_url(&credential)) {
        Ok(server) => server,
        Err(cause) => {
            tracing::warn!(%cause, "failed to load Console skills");
            return None;
        }
    };
    let workspace = workspace_key(connection, &credential);
    let headers = credential_headers(&credential);
    let loaded: Vec<Option<ConsoleSkill>> = futures::stream::iter(listed.iter().cloned())
        .map(|item| {
            let (cache, server, headers, key) = (cache.clone(), server.clone(), headers.clone(), format!("opencode-console-skill:{workspace}:{}", item.slug));
            async move {
                let get = |force: bool| {
                    let (server, headers, slug, version) = (server.clone(), headers.clone(), item.slug.clone(), item.version.clone());
                    let cache = cache.clone();
                    let key = key.clone();
                    async move {
                        cache
                            .get(&key, shared_cache::FOREVER, force, move || {
                                let (server, headers, slug, version) = (server.clone(), headers.clone(), slug.clone(), version.clone());
                                async move { download_skill(&server, &slug, &headers).await.map(|skill| (version, skill)).map_err(|e| shared_cache::LoadError::new(e, false)) }
                            })
                            .await
                    }
                };
                // Any other version, or a failure, downloads again.
                let result = match get(false).await {
                    Ok((version, skill)) if version == item.version => Ok(skill),
                    _ => get(true).await.map(|(_, skill)| skill),
                };
                match result {
                    Ok(skill) => Some(skill),
                    Err(cause) => {
                        tracing::warn!(slug = %item.slug, cause = %cause, "failed to load Console skill");
                        None
                    }
                }
            }
        })
        .buffered(8)
        .collect()
        .await;
    Some(loaded.into_iter().flatten().collect())
}

/// A client that leaves redirects to [`oc_util::http::follow`].
static NO_REDIRECTS: once_cell::sync::Lazy<reqwest::Client> = once_cell::sync::Lazy::new(|| {
    oc_util::http::client_builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_default()
});

/// `downloadSkill`: the skill bundle (through the presigned-storage redirect Console answers with, 30 s), its slug,
/// safe file paths and a `SKILL.md` that parses.
async fn download_skill(
    server: &str,
    slug: &str,
    credential: &[(String, String)],
) -> Result<ConsoleSkill, String> {
    if !crate::skills::discovery::is_safe_segment(slug) {
        return Err(format!("unsafe skill slug: {slug}"));
    }
    let url = format!(
        "{server}/api/v2/skills/{}",
        percent_encoding::utf8_percent_encode(slug, URI_COMPONENT)
    );
    let mut headers = vec![("accept".to_string(), "application/json".to_string())];
    headers.extend(credential.iter().cloned());
    let request = async {
        let response =
            oc_util::http::follow(&NO_REDIRECTS, reqwest::Method::GET, &url, headers, None)
                .await
                .map_err(|e| e.to_string())?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(format!(
                "StatusCode: non 2xx status code ({status} GET {})",
                response.url()
            ));
        }
        response.json::<Value>().await.map_err(|e| e.to_string())
    };
    let bundle = tokio::time::timeout(SKILL_TIMEOUT, request)
        .await
        .map_err(|_| "TimeoutError".to_string())??;
    let invalid = || "Expected { slug, files: [{ path, content }] }".to_string();
    let received = bundle
        .get("slug")
        .and_then(Value::as_str)
        .ok_or_else(invalid)?;
    let files: Vec<(String, String)> = bundle
        .get("files")
        .and_then(Value::as_array)
        .ok_or_else(invalid)?
        .iter()
        .map(|f| {
            Some((
                f.get("path")?.as_str()?.to_string(),
                f.get("content")?.as_str()?.to_string(),
            ))
        })
        .collect::<Option<_>>()
        .ok_or_else(invalid)?;
    if received != slug {
        return Err(format!("expected skill {slug}, received {received}"));
    }
    if let Some((path, _)) = files
        .iter()
        .find(|(path, _)| !crate::skills::discovery::is_safe_relative_path(path))
    {
        return Err(format!("unsafe skill file path: {path}"));
    }
    let Some((_, main)) = files.iter().find(|(path, _)| path == "SKILL.md") else {
        return Err(format!("skill {slug} has no SKILL.md"));
    };
    let directory = std::path::PathBuf::from(format!("/{slug}"));
    let mut skill = oc_config::sources::parse_skill(&directory, &directory.join("SKILL.md"), main)
        .map_err(|_| format!("skill {slug} has an invalid SKILL.md"))?;
    skill.path = std::path::PathBuf::from(format!("skill://{slug}/SKILL.md"));
    let mut rest: Vec<(String, String)> = files
        .into_iter()
        .filter(|(path, _)| path != "SKILL.md")
        .collect();
    rest.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(ConsoleSkill {
        skill,
        files: rest.into_iter().collect(),
    })
}
