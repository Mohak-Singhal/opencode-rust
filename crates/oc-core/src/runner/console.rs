//! OpenCode Console integration per location: config refresh, skill downloads, feature flags, and the watch task.

use std::sync::Arc;

use super::Engine;

impl Engine {
    /// `OpencodePlugin.load` + `publish`: load the location's OpenCode Console config, store it as the location's
    /// integration document and offer the Console web search when the workspace selected it. True when the document
    /// changed (the location's config must reload).
    pub async fn console_refresh(&self, directory: &str) -> bool {
        let may_have_console = std::env::var_os("OPENCODE_API_KEY").is_some_and(|v| !v.is_empty())
            || std::env::var_os("OPENCODE_MODELS_PATH").is_some_and(|v| !v.is_empty())
            || self
                .models
                .has_stored_credential(crate::console_config::INTEGRATION_ID);
        let next = if may_have_console {
            let integrations = self.models.prepared_integrations(directory).await;
            let previous = crate::console_config::snapshot(directory);
            let user_agent = format!(
                "opencode/{}/{}/{}",
                oc_util::version::CHANNEL,
                self.app.version,
                oc_util::version::ARTIFACT
            );
            let http: Arc<dyn crate::usage_limits::Http> =
                Arc::new(crate::usage_limits::ReqwestHttp::default());
            let next =
                crate::console_config::load(&integrations, http, &user_agent, &previous).await;
            if let Some(websearch) = self.app.plugins.websearch_for(directory) {
                match (&next.connection, next.offers_websearch()) {
                    (Some(connection), true) => {
                        websearch.add_provider(crate::console_config::websearch_provider_for(
                            integrations.clone(),
                            connection.clone(),
                        ))
                    }
                    _ => websearch.remove_provider(crate::console_config::WEBSEARCH_ID),
                }
            }
            next
        } else {
            if let Some(websearch) = self.app.plugins.websearch_for(directory) {
                websearch.remove_provider(crate::console_config::WEBSEARCH_ID);
            }
            crate::console_config::Snapshot::default()
        };
        crate::console_config::publish(directory, next)
    }

    /// `syncInstructionsAndSkills`: the workspace's skills download in the background, so startup and config
    /// changes never wait on them; the current ones stay until the download replaces them. A newer download
    /// replaces one still in flight. Skills apply only while the location holds the Console document unchanged
    /// (managed `integration.use: deny` withholds them).
    pub(super) fn console_skills(&self, directory: &str) {
        let snapshot = crate::console_config::snapshot(directory);
        let entries = self
            .locations
            .lock()
            .get(directory)
            .map(|l| l.entries.clone());
        let allowed = entries.is_some_and(|entries| snapshot.allowed(&entries));
        let me = self.me.clone();
        let key = directory.to_string();
        let task = tokio::spawn(async move {
            let Some(engine) = me.upgrade() else { return };
            let changed = match (&snapshot.connection, allowed) {
                (Some(connection), true) => {
                    let integrations = engine.models.prepared_integrations(&key).await;
                    match crate::console_config::load_skills(
                        &integrations,
                        connection,
                        &snapshot.skills,
                    )
                    .await
                    {
                        Some(items) => {
                            crate::console_config::set_skills(&key, snapshot.owner(), items)
                        }
                        // A failed load keeps the skills already shown.
                        None => false,
                    }
                }
                _ => crate::console_config::clear_skills(&key),
            };
            if changed && engine.app.plugins.domain_changed(&key, "skill").await {
                engine.app.bus.publish(
                    "skill.updated",
                    serde_json::json!({}),
                    Some(oc_schema::types::LocationRef {
                        directory: key,
                        workspace_id: None,
                    }),
                );
            }
        });
        if let Some(previous) = self
            .console_skill_downloads
            .lock()
            .insert(directory.to_string(), task)
        {
            previous.abort();
        }
    }

    /// `syncWatches` and `artifacts.sync`: the Console's event watches run while the location holds the Console
    /// document unchanged, the config says the workspace has watches and the `console_watches` flag is on; the
    /// `console` artifact provider is offered while the config says the member may share artifacts (and promises
    /// comment wakes while watches run). Both stop when that no longer holds. `announce`: a change of the artifact
    /// providers announces itself (`artifact.updated`); a booting location's burst announces them instead.
    pub(super) async fn console_features(&self, directory: &str, announce: bool) {
        use crate::console_config::{self, PLUGIN_ID};
        let snapshot = console_config::snapshot(directory);
        let Some(location) = self.locations.lock().get(directory).cloned() else {
            return;
        };
        let allowed = self.app.plugins.builtin_enabled(directory, PLUGIN_ID)
            && snapshot.allowed(&location.entries);
        let watching = allowed
            && snapshot.watches
            && oc_config::flag::enabled(&location.entries, "console_watches");
        let user_agent = format!(
            "opencode/{}/{}/{}",
            oc_util::version::CHANNEL,
            self.app.version,
            oc_util::version::ARTIFACT
        );
        let connection = snapshot.connection.clone().filter(|_| allowed);
        // Signed out, or the Console document withheld: nothing runs, and no credential is looked up.
        if connection.is_none()
            && !crate::console_watches::active(directory)
            && crate::console_artifacts::offered(directory).is_none()
        {
            return;
        }
        let integrations = self.models.prepared_integrations(directory).await;
        match (watching, &connection) {
            (true, Some(connection)) => match self.console_of(&integrations, connection).await {
                Ok(console) => {
                    let host = crate::console_watches::AppHost::new(&self.app, user_agent.clone());
                    crate::console_watches::sync(directory, console, host);
                }
                Err(cause) => tracing::warn!(%cause, "failed to start Console event watches"),
            },
            _ => {
                let host = crate::console_watches::AppHost::new(&self.app, user_agent.clone());
                crate::console_watches::sync(directory, None, host);
            }
        }
        let offered = connection
            .filter(|_| allowed && snapshot.artifacts)
            .map(|connection| crate::console_artifacts::Current {
                connection,
                wakes: watching,
                integrations: integrations.clone(),
                user_agent,
            });
        if crate::console_artifacts::sync(directory, offered)
            && announce
            && self.app.plugins.domain_changed(directory, "artifact").await
        {
            let at = oc_schema::types::LocationRef {
                directory: directory.to_string(),
                workspace_id: None,
            };
            self.app
                .bus
                .publish("artifact.updated", serde_json::json!({}), Some(at));
        }
    }

    /// The Console workspace a connection signed in to, for its event watches: `None` when the connection has no
    /// credential of its own. Every request resolves the credential again, so a refreshed token is the one sent.
    pub(super) async fn console_of(
        &self,
        integrations: &Arc<oc_ai::credentials::integration::Integrations>,
        connection: &oc_ai::credentials::integration::ConnectionInfo,
    ) -> Result<Option<crate::console_watches::Console>, String> {
        use oc_ai::credentials::CredentialValue;
        use oc_ai::credentials::flows::console::{credential_headers, server_url};
        let credential = integrations
            .resolve(connection)
            .await
            .map_err(|e| e.to_string())?;
        let credential = match credential {
            Some(c) if !matches!(c, CredentialValue::External { .. }) => c,
            _ => return Ok(None),
        };
        let server = oc_tools::websearch::normalize_server(&server_url(&credential))?;
        let key = crate::console_config::workspace_key(connection, &credential);
        let (integrations, connection) = (integrations.clone(), connection.clone());
        let headers: crate::console_watches::HeadersFn = Arc::new(move || {
            let (integrations, connection) = (integrations.clone(), connection.clone());
            Box::pin(async move {
                match integrations
                    .resolve(&connection)
                    .await
                    .map_err(|e| e.to_string())?
                {
                    Some(c) if !matches!(c, CredentialValue::External { .. }) => {
                        Ok(credential_headers(&c))
                    }
                    _ => Err("OpenCode Console is not connected".to_string()),
                }
            })
        });
        Ok(Some(crate::console_watches::Console {
            key,
            server,
            headers,
        }))
    }

    /// Check the Console config again every minute while signed in, and on every `credential.switched` for
    /// `opencode`; a changed document reloads the location's config.
    pub(super) fn console_watch(&self, directory: &str) {
        let mut consoles = self.consoles.lock();
        if consoles.contains_key(directory) {
            return;
        }
        let mut events = self.app.bus.subscribe();
        let me = self.me.clone();
        let key = directory.to_string();
        consoles.insert(
            directory.to_string(),
            tokio::spawn(async move {
                loop {
                    let connected = crate::console_config::snapshot(&key).connection.is_some();
                    tokio::select! {
                        _ = tokio::time::sleep(crate::console_config::POLL), if connected => {}
                        event = events.recv() => match event {
                            Ok(event)
                                if event.kind == "credential.switched"
                                    && event.data.get("integrationID").and_then(serde_json::Value::as_str) == Some(crate::console_config::INTEGRATION_ID) => {}
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                            _ => continue,
                        },
                    }
                    let Some(engine) = me.upgrade() else { return };
                    let reloaded = engine.console_refresh(&key).await;
                    if reloaded && let Err(error) = engine.reload_location(&key).await {
                        tracing::error!(directory = %key, error = %error, "failed to reload config");
                    }
                    engine.console_skills(&key);
                    // A changed document reloads the location, whose plugins announce their artifact providers again.
                    engine.console_features(&key, !reloaded).await;
                }
            }),
        );
    }
}
