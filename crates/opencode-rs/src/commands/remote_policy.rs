//! `ServiceConfig.assertRemoteAllowed` (`cli/src/services/service-config.ts`, v2.4.6 #68919): a read-only policy
//! check against an already-running service (it never starts one or mints a pairing code), so a deny policy fails
//! before the consent prompt, tunnel provisioning, restart, or saving `remote=true`.

use oc_util::Global;
use serde_json::Value;

use crate::client::{Client, Req};
use crate::service;
use crate::service::ServiceConfig;

pub(super) const REMOTE_ACCESS_OFF: &str =
    "Blocked by configuration policy: remote access is turned off";

/// Fails when the service's base configuration denies `experimental.server.pair`. Without `client` it asks the
/// running service, if one is up.
pub(super) async fn assert_remote_allowed(
    global: &Global,
    config: &ServiceConfig,
    client: Option<&Client>,
) -> anyhow::Result<()> {
    let discovered;
    let client = match client {
        Some(client) => client,
        None => {
            let Some(endpoint) = service::discover(&config.options(false).file, None).await else {
                return Ok(());
            };
            discovered = Client::new(&endpoint);
            &discovered
        }
    };
    let directory = global.config.display().to_string();
    let entries = client
        .call("config.get", Req::new().location(&directory))
        .await?;
    if denies_remote_access(&entries) {
        anyhow::bail!(REMOTE_ACCESS_OFF);
    }
    Ok(())
}

/// The newest-reversed `experimental.server.pair` statement for a resource that matches everything.
pub(super) fn denies_remote_access(entries: &Value) -> bool {
    let documents = entries.as_array().into_iter().flatten().rev();
    documents
        .filter(|entry| entry["type"] == "document")
        .flat_map(|entry| entry["info"]["policies"].as_array().into_iter().flatten())
        .filter(|item| {
            item["action"] == "experimental.server.pair"
                && item["resource"].as_str().is_some_and(matches_star)
        })
        .last()
        .is_some_and(|item| item["effect"] == "deny")
}

/// `/^\**[*?]\**$/`: a resource pattern that matches every resource.
fn matches_star(resource: &str) -> bool {
    !resource.is_empty()
        && resource.chars().all(|c| c == '*' || c == '?')
        && resource.chars().filter(|c| *c == '?').count() <= 1
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{denies_remote_access, matches_star};

    #[test]
    fn reads_the_earliest_loaded_document_statement() {
        let document = |effect: &str| {
            json!({"type": "document", "info": {"policies": [
                {"action": "experimental.server.pair", "resource": "*", "effect": effect}
            ]}})
        };
        assert!(denies_remote_access(&json!([document("deny")])));
        // Earliest-loaded wins: a later user file cannot allow what managed policy denies.
        assert!(denies_remote_access(&json!([
            document("deny"),
            document("allow")
        ])));
        assert!(!denies_remote_access(&json!([
            document("allow"),
            document("deny")
        ])));
        assert!(!denies_remote_access(&json!([
            {"type": "source", "info": {"policies": [
                {"action": "experimental.server.pair", "resource": "*", "effect": "deny"}
            ]}}
        ])));
        assert!(!denies_remote_access(&json!([])));
    }

    #[test]
    fn only_patterns_matching_everything_count() {
        for star in ["*", "**", "?", "*?*", "**?"] {
            assert!(matches_star(star), "{star}");
        }
        for other in ["", "a*", "??", "*a"] {
            assert!(!matches_star(other), "{other}");
        }
    }
}
