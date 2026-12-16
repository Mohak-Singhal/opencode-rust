//! The OpenCode Console workspace configuration (`packages/core/src/plugin/provider/opencode.ts` `load`,
//! `publish`, `fetchConfig`, the web search registration and the polling): while a location is signed in to
//! OpenCode Console, the Console's `GET /api/v2/config` (providers, remote MCP servers, policies and the web search
//! selection) merges as an integration config document, loaded right after managed policies.
//!
//! With a config, the workspace's instructions (`GET /api/v2/instructions`) join the discovered instruction files
//! as `OpenCode Console instruction <id>`, and its skills (`GET /api/v2/skills`, each downloaded from
//! `/api/v2/skills/<slug>` through the redirects Console answers with) join the skills as `skill://<slug>/SKILL.md`.
//! Every location signed in to the same workspace shares one fetch of each through the [`SharedCache`], reused for
//! a minute; each list keeps its last copy through a failure, so a failing list never holds back the config and its
//! policies. Each request times out after 5 seconds.

mod error;
mod fetch;
mod skills;
mod snapshot;
mod sso;

use crate::console::usage_limits::Http;
use crate::shared_cache;
use crate::shared_cache::SharedCache;
use oc_ai::credentials::CredentialValue;
use oc_ai::credentials::flows::console::{SIGNED_OUT_MESSAGE, server_url};
use oc_ai::credentials::integration::{ConnectionInfo, IntegrationError, Integrations};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

pub use self::error::LoadError;
pub use self::fetch::{LISTS_HEADER, Remote, fetch_config, workspace_key};
use self::fetch::{Workspace, workspace};
pub use self::skills::{load_skills, load_skills_with};
pub use self::snapshot::{
    ConsoleSkill, ConsoleSkills, Instruction, SkillRef, Snapshot, clear_skills, documents, forget,
    publish, set_skills, skill_files, skills, snapshot,
};
pub(crate) use self::sso::encode_uri_component;
pub use self::sso::sso_url;

/// The integration of the OpenCode Console sign-in.
pub const INTEGRATION_ID: &str = "opencode";
/// The built-in plugin that loads it.
pub const PLUGIN_ID: &str = "opencode.provider.opencode";
/// The Console web search provider id.
pub const WEBSEARCH_ID: &str = "opencode";
/// How often a signed-in location checks the Console config again.
pub const POLL: Duration = Duration::from_secs(60);
/// How long one fetch of the workspace's config and lists is shared (`load(maxAge)`).
pub const MAX_AGE: Duration = Duration::from_secs(60);
/// The limit on each Console config or list request.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// The limit on one skill download.
pub const SKILL_TIMEOUT: Duration = Duration::from_secs(30);

fn organization_name(credential: &CredentialValue) -> Option<String> {
    credential
        .metadata()
        .and_then(|m| m.get("orgName"))
        .and_then(Value::as_str)
        .map(String::from)
}

/// `load()`: the active OpenCode Console connection's config, reporting `needs_auth` statuses. A load that fails
/// for the connection already in place keeps its last config: dropping it would lift organization policy while
/// personal credentials keep working.
pub async fn load(
    integrations: &Integrations,
    http: Arc<dyn Http>,
    user_agent: &str,
    previous: &Snapshot,
) -> Snapshot {
    load_with(
        &shared_cache::GLOBAL,
        MAX_AGE,
        integrations,
        http,
        user_agent,
        previous,
    )
    .await
}

/// [`load`] through `cache`, reusing a fetch younger than `max_age`.
pub async fn load_with(
    cache: &Arc<SharedCache>,
    max_age: Duration,
    integrations: &Integrations,
    http: Arc<dyn Http>,
    user_agent: &str,
    previous: &Snapshot,
) -> Snapshot {
    let connection = integrations.active(INTEGRATION_ID).await.ok().flatten();
    let Some(connection) = connection else {
        return Snapshot::default();
    };
    let result: Result<Snapshot, LoadError> = async {
        let credential = integrations
            .resolve(&connection)
            .await
            .map_err(|error| match error {
                IntegrationError::Authorization(message) if message == SIGNED_OUT_MESSAGE => {
                    LoadError::SignedOut
                }
                other => LoadError::Other(other.to_string()),
            })?;
        match credential {
            None | Some(CredentialValue::External { .. }) => Ok(Snapshot {
                connection: Some(connection.clone()),
                ..Snapshot::default()
            }),
            Some(credential) => {
                let Workspace {
                    remote,
                    instructions,
                    skills,
                    watches,
                    artifacts,
                } = workspace(cache, max_age, http, user_agent, &connection, &credential).await?;
                Ok(Snapshot {
                    remote,
                    instructions,
                    skills,
                    connection: Some(connection.clone()),
                    organization: organization_name(&credential),
                    account: oc_config::policy::account(credential.metadata()),
                    watches,
                    artifacts,
                })
            }
        }
    }
    .await;
    match result {
        Ok(next) => {
            integrations.set_status(INTEGRATION_ID, &connection, None);
            next
        }
        Err(cause) => {
            if let Some(status) = cause.status() {
                integrations.set_status(INTEGRATION_ID, &connection, Some(status));
            }
            tracing::warn!(cause = %cause, "failed to load OpenCode provider config");
            let same =
                previous.connection.as_ref().map(ConnectionInfo::key) == Some(connection.key());
            if same {
                Snapshot {
                    remote: previous.remote.clone(),
                    instructions: previous.instructions.clone(),
                    skills: previous.skills.clone(),
                    connection: Some(connection),
                    organization: previous.organization.clone(),
                    account: previous.account.clone(),
                    watches: previous.watches,
                    artifacts: previous.artifacts,
                }
            } else {
                Snapshot {
                    connection: Some(connection),
                    ..Snapshot::default()
                }
            }
        }
    }
}

/// The Console web search provider for a snapshot's connection (`search(providerID, connection)`): every search
/// checks that the same connection is still active.
pub fn websearch_provider_for(
    integrations: Arc<Integrations>,
    connection: ConnectionInfo,
) -> Arc<dyn oc_tools::websearch::SearchProvider> {
    use oc_tools::websearch::{ConsoleCredential, ConsoleProvider};
    let credential: oc_tools::websearch::ConsoleCredentialFn = Arc::new(move || {
        let (integrations, connection) = (integrations.clone(), connection.clone());
        Box::pin(async move {
            let active = integrations.active(INTEGRATION_ID).await.ok().flatten();
            if active.as_ref().map(ConnectionInfo::key) != Some(connection.key()) {
                return Err("OpenCode Console connection changed".to_string());
            }
            let credential = integrations
                .resolve(
                    active
                        .as_ref()
                        .expect("active matched Some(connection key) above"),
                )
                .await
                .map_err(|e| e.to_string())?;
            let credential = match credential {
                Some(c) if !matches!(c, CredentialValue::External { .. }) => c,
                _ => return Err("OpenCode Console is not connected".to_string()),
            };
            let token = match &credential {
                CredentialValue::Oauth { access, .. } => access.clone(),
                CredentialValue::Key { key, .. } => key.clone(),
                CredentialValue::External { .. } => String::new(),
            };
            let org_id = credential
                .metadata()
                .and_then(|m| m.get("orgID"))
                .and_then(Value::as_str)
                .map(String::from);
            Ok(ConsoleCredential {
                token,
                org_id,
                server: Some(server_url(&credential)),
            })
        })
    });
    Arc::new(ConsoleProvider::new(WEBSEARCH_ID, credential))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers_websearch_only_for_remote_opencode_selection_with_connection() {
        use oc_ai::credentials::integration::ConnectionInfo;
        use serde_json::json;
        let remote = oc_config::schema::Info::from_value(&json!({
            "websearch": {"provider": "opencode"}
        }))
        .expect("remote decodes");
        let connection = ConnectionInfo::Credential {
            id: "cred_1".into(),
            label: "OpenCode".into(),
            method: "oauth".into(),
            status: None,
            experimental: None,
        };
        let snapshot = Snapshot {
            remote: Some(remote.clone()),
            connection: Some(connection.clone()),
            ..Snapshot::default()
        };
        assert!(snapshot.offers_websearch());
        let signed_out = Snapshot {
            remote: Some(remote),
            ..Snapshot::default()
        };
        assert!(!signed_out.offers_websearch());
        let other = oc_config::schema::Info::from_value(&json!({
            "websearch": {"provider": "exa"}
        }))
        .expect("remote decodes");
        let other = Snapshot {
            remote: Some(other),
            connection: Some(connection),
            ..Snapshot::default()
        };
        assert!(!other.offers_websearch());
    }

    #[test]
    fn sso_urls_stay_under_the_console_base_path() {
        assert_eq!(
            sso_url("https://opencode.ai/console", "conn 1").unwrap(),
            "https://opencode.ai/console/auth/sso/conn%201/start?redirectTo=%2Fconsole%2F"
        );
        assert_eq!(
            sso_url("https://dev.example/", "c").unwrap(),
            "https://dev.example/auth/sso/c/start?redirectTo=%2F"
        );
    }
}
