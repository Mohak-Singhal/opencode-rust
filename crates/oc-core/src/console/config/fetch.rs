//! Fetching the Console config and its instruction and skill lists, shared per workspace.

use super::REQUEST_TIMEOUT;
use super::error::{LoadError, shared, sso_required, status_failure};
use super::snapshot::{Instruction, SkillRef, skills};
use super::sso::sso_url;
use crate::console::usage_limits::Http;
use crate::shared_cache::SharedCache;
use oc_ai::credentials::CredentialValue;
use oc_ai::credentials::flows::console::{credential_headers, server_url};
use oc_ai::credentials::integration::ConnectionInfo;
use oc_config::schema::Info;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

/// The `GET /api/v2/config` response header Console sends while the caller has workspace instructions and skills
/// (2.3.0, #63259).
pub const LISTS_HEADER: &str = "x-opencode-instructions-skills";

/// Console's config answer: the config, and whether the workspace has instructions and skills to fetch, event
/// watches, and artifacts the member may share.
#[derive(Debug, Clone)]
pub struct Remote {
    pub info: Info,
    pub lists: bool,
    pub watches: bool,
    pub artifacts: bool,
}

/// `fetchConfig`: the Console's config, `None` when it has none (404). A Console that accepts the connection but
/// never answers would otherwise hold the load, including the one at startup, so it times out after 5 seconds.
pub async fn fetch_config(
    http: &dyn crate::console::usage_limits::Http,
    user_agent: &str,
    credential: &CredentialValue,
) -> Result<Option<Remote>, LoadError> {
    match tokio::time::timeout(
        REQUEST_TIMEOUT,
        fetch_config_now(http, user_agent, credential),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => Err(LoadError::Transient("TimeoutError".into())),
    }
}

async fn fetch_config_now(
    http: &dyn crate::console::usage_limits::Http,
    user_agent: &str,
    credential: &CredentialValue,
) -> Result<Option<Remote>, LoadError> {
    let server = server_url(credential);
    let url = format!("{server}/api/v2/config");
    let mut headers = vec![
        ("user-agent".to_string(), user_agent.to_string()),
        ("accept".to_string(), "application/json".to_string()),
    ];
    headers.extend(credential_headers(credential));
    let response = http
        .get(&url, &headers)
        .await
        .map_err(LoadError::Transient)?;
    let body = || serde_json::from_str::<Value>(&response.body).ok();
    match response.status {
        404 => return Ok(None),
        401 if body().and_then(|b| b.get("_tag").cloned()) == Some(json!("Unauthorized")) => {
            return Err(LoadError::SignedOut);
        }
        403 => {
            if let Some(b) = body()
                && b.get("_tag") == Some(&json!("SsoRequired"))
                && b.get("orgId").is_some_and(Value::is_string)
                && let Some(connection) = b.get("connectionId").and_then(Value::as_str)
            {
                let organization = credential
                    .metadata()
                    .and_then(|m| m.get("orgName"))
                    .and_then(Value::as_str)
                    .map(String::from);
                let url = sso_url(&server, connection).map_err(LoadError::Other)?;
                return Err(LoadError::SsoRequired { organization, url });
            }
        }
        _ => {}
    }
    if !(200..300).contains(&response.status) {
        return Err(status_failure(response.status, &url));
    }
    let watches = response.header(crate::console::watches::HEADER).is_some();
    let lists = response.header(LISTS_HEADER).is_some();
    let artifacts = response.header(crate::console::artifacts::HEADER).is_some();
    let body: Value =
        serde_json::from_str(&response.body).map_err(|e| LoadError::Other(e.to_string()))?;
    let info = oc_config::integration::decode_remote(&body).map_err(LoadError::Other)?;
    Ok(Some(Remote {
        info,
        lists,
        watches,
        artifacts,
    }))
}

/// `fetchList`: a 404 (none in the workspace) or a 403 other than SSO (the sign-in may not read them) is an empty
/// list. Any other error, including a malformed body, fails, so the caller keeps the last list.
async fn fetch_list<T>(
    http: &dyn Http,
    user_agent: &str,
    credential: &CredentialValue,
    path: &str,
    decode: impl Fn(&Value) -> Option<Vec<T>>,
) -> Result<Vec<T>, LoadError> {
    let url = format!("{}{path}", server_url(credential));
    let mut headers = vec![
        ("user-agent".to_string(), user_agent.to_string()),
        ("accept".to_string(), "application/json".to_string()),
    ];
    headers.extend(credential_headers(credential));
    let request = async {
        let response = http
            .get(&url, &headers)
            .await
            .map_err(LoadError::Transient)?;
        if response.status == 404 || (response.status == 403 && !sso_required(&response.body)) {
            return Ok(vec![]);
        }
        if !(200..300).contains(&response.status) {
            return Err(status_failure(response.status, &url));
        }
        let body: Value =
            serde_json::from_str(&response.body).map_err(|e| LoadError::Other(e.to_string()))?;
        decode(&body).ok_or_else(|| LoadError::Other(format!("Invalid {path} response")))
    };
    tokio::time::timeout(REQUEST_TIMEOUT, request)
        .await
        .unwrap_or_else(|_| Err(LoadError::Transient("TimeoutError".into())))
}

/// `{instructions: [{id, content}]}`.
fn decode_instructions(body: &Value) -> Option<Vec<Instruction>> {
    body.get("instructions")?
        .as_array()?
        .iter()
        .map(|i| {
            Some(Instruction {
                id: i.get("id")?.as_str()?.to_string(),
                content: i.get("content")?.as_str()?.to_string(),
            })
        })
        .collect()
}

/// `{skills: [{slug, version}]}`.
fn decode_skills(body: &Value) -> Option<Vec<SkillRef>> {
    body.get("skills")?
        .as_array()?
        .iter()
        .map(|s| {
            Some(SkillRef {
                slug: s.get("slug")?.as_str()?.to_string(),
                version: s.get("version")?.as_str()?.to_string(),
            })
        })
        .collect()
}

/// `workspaceKey`: API keys carry no account or org, so the sign-in itself identifies the workspace.
pub fn workspace_key(connection: &ConnectionInfo, credential: &CredentialValue) -> String {
    let org = credential
        .metadata()
        .and_then(|m| m.get("orgID"))
        .cloned()
        .unwrap_or(Value::Null);
    json!([server_url(credential), connection.key(), org]).to_string()
}

/// What one fetch of the config shares: the config, or Console's answer for this sign-in. A sign-in error is
/// shared like a config rather than replaced by the last config, as a network failure is.
pub(super) type ConfigAnswer = Result<Option<Remote>, LoadError>;

/// What one load of the workspace found: its config with the headers' flags, instructions and skills.
#[derive(Default)]
pub(super) struct Workspace {
    pub(super) remote: Option<Info>,
    pub(super) instructions: Vec<Instruction>,
    pub(super) skills: Vec<SkillRef>,
    pub(super) watches: bool,
    pub(super) artifacts: bool,
}

/// The workspace's config through the cache, then its instructions and skills together (each its own entry).
pub(super) async fn workspace(
    cache: &Arc<SharedCache>,
    max_age: Duration,
    http: Arc<dyn Http>,
    user_agent: &str,
    connection: &ConnectionInfo,
    credential: &CredentialValue,
) -> Result<Workspace, LoadError> {
    let workspace = workspace_key(connection, credential);
    let answer = {
        let (http, user_agent, credential) =
            (http.clone(), user_agent.to_string(), credential.clone());
        cache
            .get(
                &format!("opencode-console:{workspace}"),
                max_age,
                false,
                move || {
                    let (http, user_agent, credential) =
                        (http.clone(), user_agent.clone(), credential.clone());
                    async move {
                        match fetch_config(&*http, &user_agent, &credential).await {
                            Ok(remote) => Ok::<ConfigAnswer, _>(Ok(remote)),
                            Err(error) if error.status().is_some() => Ok(Err(error)),
                            Err(error) => Err(shared(error)),
                        }
                    }
                },
            )
            .await
            .map_err(|e| LoadError::Other(e.message))?
    };
    let Some(Remote {
        info: remote,
        lists,
        watches,
        artifacts,
    }) = answer?
    else {
        return Ok(Workspace::default());
    };
    // Instructions and skills are fetched only when the config says the workspace has them.
    if !lists {
        return Ok(Workspace {
            remote: Some(remote),
            watches,
            artifacts,
            ..Workspace::default()
        });
    }
    let list = |name: &str| {
        (
            cache.clone(),
            format!("opencode-console-{name}:{workspace}"),
            http.clone(),
            user_agent.to_string(),
            credential.clone(),
        )
    };
    let (cache_a, key_a, http_a, ua_a, credential_a) = list("instructions");
    let (cache_b, key_b, http_b, ua_b, credential_b) = list("skills");
    let (instructions, skills) = tokio::join!(
        async move {
            cache_a
                .get(&key_a, max_age, false, move || {
                    let (http, user_agent, credential) =
                        (http_a.clone(), ua_a.clone(), credential_a.clone());
                    async move {
                        fetch_list(
                            &*http,
                            &user_agent,
                            &credential,
                            "/api/v2/instructions",
                            decode_instructions,
                        )
                        .await
                        .map_err(shared)
                    }
                })
                .await
                .unwrap_or_default()
        },
        async move {
            cache_b
                .get(&key_b, max_age, false, move || {
                    let (http, user_agent, credential) =
                        (http_b.clone(), ua_b.clone(), credential_b.clone());
                    async move {
                        fetch_list(
                            &*http,
                            &user_agent,
                            &credential,
                            "/api/v2/skills",
                            decode_skills,
                        )
                        .await
                        .map_err(shared)
                    }
                })
                .await
                .unwrap_or_default()
        },
    );
    Ok(Workspace {
        remote: Some(remote),
        instructions,
        skills,
        watches,
        artifacts,
    })
}
