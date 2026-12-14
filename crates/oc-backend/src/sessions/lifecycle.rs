//! Session lifecycle: create, update, fork (and its hook), move, recursive remove, plus the
//! per-session instruction entries and environment variables.

use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use oc_core::bus::without_location as unlocated;
use oc_core::inbox::{self, Scope};
use oc_core::session::CreateInput;
use oc_schema::event::{Delivery, InboxItem, InstructionEntryValue, SessionEvent};
use oc_schema::types::{ForkBoundary, ForkBoundaryType, LocationRef, SessionInfo};
use oc_server::{ApiError, generated as api};
use serde_json::{Value, json};

use crate::engine::Engine;
use crate::store;
use crate::util::{conv, defect, defect_chain, from_json};

use super::{delivery, session_error};

/// `Session.move` resolves `~`, `~/` and, on Windows, `~\\` against the user's home directory.
fn expand_move_home(value: &str, home: &Path, windows: bool) -> PathBuf {
    if value == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = value.strip_prefix("~/") {
        return home.join(rest);
    }
    if windows && let Some(rest) = value.strip_prefix("~\\") {
        return rest
            .split(['\\', '/'])
            .filter(|part| !part.is_empty())
            .fold(home.to_path_buf(), |path, part| path.join(part));
    }
    PathBuf::from(value)
}

impl Engine {
    /// Only user-facing session input handlers call this. In-process automation, plugin, and subagent prompts
    /// must not wake sessions the user deliberately archived.
    pub(crate) fn unarchive_user_session(&self, id: &str) -> Result<(), ApiError> {
        self.app.sessions.unarchive(id).map_err(session_error)
    }

    pub fn session_api(&self, s: &SessionInfo) -> Result<api::SessionInfo, ApiError> {
        crate::util::session_info(s)
    }

    pub async fn create_session(
        &self,
        cwd: &str,
        body: api::SessionCreateBody,
    ) -> Result<api::SessionInfo, ApiError> {
        // Upstream resolves the project of a relative directory and fails with a defect (500
        // `UnknownError` with a ref); `AbsolutePath` carries no check, so it is not a 400.
        if let Some(dir) = body.location.as_ref().map(|l| &l.directory)
            && body.parent_id.is_none()
            && !std::path::Path::new(dir).has_root()
        {
            return Err(ApiError::defect(format!(
                "relative session directory: {dir}"
            )));
        }
        let input = CreateInput {
            id: body.id,
            parent_id: body.parent_id.clone(),
            location: if body.parent_id.is_some() {
                None
            } else {
                Some(LocationRef {
                    directory: body
                        .location
                        .map(|l| l.directory)
                        .unwrap_or_else(|| cwd.to_string()),
                    workspace_id: None,
                })
            },
            title: body.title,
            agent: body.agent,
            model: body.model.map(crate::util::core_model_ref),
            metadata: body.metadata.map(conv).transpose()?,
            permissions: body.permissions.map(conv).transpose()?,
        };
        let session = self
            .app
            .sessions
            .create(input)
            .await
            .map_err(session_error)?;
        // Upstream activates the session's location right away (`project.updated` follows
        // `session.created`); boot it here too so location events keep that order.
        let _ = self.locations.get(&session.location.directory).await;
        self.session_api(&session)
    }

    /// `Session.remove`: interrupt, wait idle, cancel the session's jobs, clear environment, delete, then remove the
    /// children. The parent goes first: an interrupted child settles through the report path, and a report admitted
    /// just before the parent's deletion would wake an execution whose lifecycle write then fails.
    pub fn remove_session<'a>(
        &'a self,
        id: &'a str,
    ) -> futures::future::BoxFuture<'a, Result<(), ApiError>> {
        Box::pin(async move {
            self.session(id)?;
            if let Some(c) = self.app.coordinator.get() {
                c.interrupt(id, Some(oc_core::coordinator::Reason::User), false)
                    .await;
                c.await_idle(id).await;
            }
            self.app.jobs.cancel_session(id);
            self.app.model_transport.close(id);
            let children = store::children(&self.app.db, id).map_err(defect)?;
            self.app.environments.lock().remove(id);
            self.app
                .bus
                .commit_one(SessionEvent::Deleted {
                    session_id: id.into(),
                })
                .map_err(defect_chain)?;
            store::remove_aggregate(&self.app.db, id).map_err(defect)?;
            for child in children {
                self.remove_session(&child).await?;
            }
            Ok(())
        })
    }

    pub async fn update_session(
        &self,
        id: &str,
        body: api::SessionUpdateBody,
    ) -> Result<(), ApiError> {
        self.session(id)?;
        if let Some(title) = body.title {
            if title.is_empty() {
                // Regeneration runs in the session's location, which must still exist.
                self.session_scope(id).await?;
                match &self.runner {
                    Some(r) => {
                        if let Err(e) = r.generate_title(id).await {
                            tracing::warn!(session = id, error = %e, "title generation failed");
                        }
                    }
                    None => tracing::debug!(
                        session = id,
                        "title generation requested but no session runner is installed"
                    ),
                }
            } else {
                unlocated(|| self.app.sessions.rename(id, &title)).map_err(session_error)?;
            }
        }
        if let Some(m) = body.metadata {
            let metadata = conv(m)?;
            unlocated(|| self.app.sessions.set_metadata(id, metadata)).map_err(session_error)?;
        }
        if let Some(p) = body.permissions {
            let permissions = conv(p)?;
            unlocated(|| self.app.sessions.set_permissions(id, permissions))
                .map_err(session_error)?;
        }
        if let Some(archived) = body.archived {
            let result = unlocated(|| {
                if archived {
                    self.app.sessions.archive(id)
                } else {
                    self.app.sessions.unarchive(id)
                }
            });
            result.map_err(session_error)?;
        }
        Ok(())
    }

    /// `Session.fork`.
    pub fn fork_session(
        &self,
        id: &str,
        before: Option<String>,
    ) -> Result<api::SessionInfo, ApiError> {
        let parent = self.session(id)?;
        let db = &self.app.db;
        let boundary: Option<String> = db
            .with(|c| {
                use rusqlite::OptionalExtension;
                match &before {
                    Some(b) => c
                        .query_row(
                            "SELECT id FROM session_message WHERE session_id = ? AND id = ? ORDER BY seq DESC LIMIT 1",
                            [id, b.as_str()],
                            |r| r.get(0),
                        )
                        .optional(),
                    None => c
                        .query_row("SELECT id FROM session_message WHERE session_id = ? ORDER BY seq DESC LIMIT 1", [id], |r| r.get(0))
                        .optional(),
                }
            })
            .map_err(defect)?;
        let Some(boundary) = boundary else {
            return Err(match before {
                Some(b) => ApiError::message_not_found(id, b),
                None => ApiError::invalid_request(format!("Cannot fork empty session: {id}"))
                    .with_kind("empty_session"),
            });
        };
        let new_id = oc_schema::id::session();
        let instructions = store::instruction_current(db, &parent.id).map_err(defect)?;
        let entries = store::instruction_entries(db, &parent.id, true)
            .map_err(defect)?
            .into_iter()
            .map(|(key, value, removed)| InstructionEntryValue {
                key,
                value,
                removed,
            })
            .collect();
        // The fork route runs outside any location since 2.2, so `session.forked` carries none.
        unlocated(|| {
            self.app.bus.commit_one(SessionEvent::Forked {
                session_id: new_id.clone(),
                parent_id: parent.id.clone(),
                boundary: ForkBoundary {
                    kind: if before.is_some() {
                        ForkBoundaryType::Before
                    } else {
                        ForkBoundaryType::Through
                    },
                    message_id: boundary,
                },
                instructions,
                instruction_entries: Some(entries),
            })
        })
        .map_err(defect_chain)?;
        let s = self
            .session(&new_id)
            .map_err(|_| defect("forked session missing"))?;
        self.session_api(&s)
    }

    /// The `fork` session hook, run in the fork's location once its plugins are active (2.3.0, #63235): the built-in
    /// fork notice plugin admits its notice, then plugins' hooks run. A failure is logged; the fork stays.
    pub async fn fork_hook(&self, id: &str) {
        let result: Result<(), String> = async {
            let (_, loc) = self.session_scope(id).await.map_err(|e| e.to_string())?;
            self.app.plugins.await_activation(&loc.key).await;
            if self
                .app
                .plugins
                .builtin_enabled(&loc.key, oc_core::fork_notice::PLUGIN_ID)
            {
                oc_core::fork_notice::admit(&self.app.sessions, id)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            if self.app.plugins.has_hook(&loc.key, "session.fork", None) {
                self.app
                    .plugins
                    .trigger(&loc.key, "session.fork", json!({ "sessionID": id }))
                    .await
                    .map_err(|e| e.to_string())?;
            }
            Ok(())
        }
        .await;
        if let Err(cause) = result {
            tracing::warn!(sessionID = %id, %cause, "fork hook failed");
        }
    }

    /// `Session.move`.
    pub async fn move_session(&self, id: &str, body: api::SessionMoveBody) -> Result<(), ApiError> {
        self.move_session_from(id, body, false).await.map(|_| ())
    }

    /// [`Engine::move_session`]; `running` when the session's own drain moves it (the `opencode.session_move` tool).
    /// The destination's plugins then activate in the background behind that drain: a destination this boots
    /// announces itself once the drain yields, and its directory is returned to finish that boot.
    pub fn move_session_from<'a>(
        &'a self,
        id: &'a str,
        body: api::SessionMoveBody,
        running: bool,
    ) -> futures::future::BoxFuture<'a, Result<Option<String>, ApiError>> {
        Box::pin(async move {
            let session = self.session(id)?;
            let value = body.directory.trim();
            let home = self.home().to_path_buf();
            let expanded = expand_move_home(value, &home, cfg!(windows));
            let requested =
                oc_git::paths::resolve(Path::new(&session.location.directory), &expanded);
            let directory = std::path::PathBuf::from(oc_core::session::physical_directory(
                &requested.display().to_string(),
            ));
            let dir_s = directory.display().to_string();
            let Ok(meta) = std::fs::metadata(&directory) else {
                return Err(ApiError::invalid_request(format!(
                    "Directory does not exist: {dir_s}"
                )));
            };
            if !meta.is_dir() {
                return Err(ApiError::invalid_request(format!(
                    "Not a directory: {dir_s}"
                )));
            }
            let project = oc_core::project::resolve_and_persist(&self.app.bus, &directory)
                .await
                .map_err(defect)?;
            let destination = if running {
                self.locations.get_activating(&dir_s).await
            } else {
                self.locations.get(&dir_s).await
            };
            if let Err(e) = destination {
                tracing::warn!(directory = dir_s, error = %e, "session move destination unavailable");
                return Err(ApiError::invalid_request(format!(
                    "Directory is unavailable: {dir_s}"
                )));
            }
            let subpath =
                oc_git::paths::relative(&project.directory, &directory).replace('\\', "/");
            let location = LocationRef {
                directory: dir_s.clone(),
                workspace_id: None,
            };
            let active = self.is_active(id);
            let unavailable = !active
                && !std::fs::metadata(&session.location.directory).is_ok_and(|m| m.is_dir());
            let lock = self.app.sessions.locks.get(id);
            {
                let _g = lock.lock().await;
                let latest = self.session(id)?;
                // Upstream applies an idle move directly and only an active execution takes the inbox
                // handoff. Recheck activity and location under the lock, because either can change while
                // the destination is resolved.
                if (unavailable || !active)
                    && latest.location.directory == session.location.directory
                    && latest.location.workspace_id == session.location.workspace_id
                    && !self.is_active(id)
                {
                    // Close the warm connection so the first turn in the destination reconnects with its
                    // provider configuration.
                    self.app.model_transport.close(id);
                    let mut events: Vec<oc_core::bus::Durable1> = inbox::list(&self.app.bus, id)
                        .map_err(defect)?
                        .into_iter()
                        .filter(|r| r.kind == "move")
                        .map(|r| {
                            SessionEvent::InboxCancelled {
                                session_id: id.into(),
                                inbox_id: r.id,
                            }
                            .into()
                        })
                        .collect();
                    events.push(
                        SessionEvent::Moved {
                            session_id: id.into(),
                            location,
                            project_id: project.id.clone(),
                            subpath: Some(subpath),
                        }
                        .into(),
                    );
                    // `SessionMove` is a global service and the route has no location middleware: no envelope location.
                    unlocated(|| self.app.bus.commit(events)).map_err(defect_chain)?;
                } else {
                    let payload = json!({"location": {"directory": dir_s}, "projectID": project.id, "subpath": subpath});
                    self.app
                        .bus
                        .commit_one(SessionEvent::InboxEnqueued {
                            session_id: id.into(),
                            inbox_id: oc_schema::id::message(),
                            item: InboxItem {
                                kind: "move".into(),
                                payload,
                                delivery: delivery(body.delivery).unwrap_or(Delivery::Steer),
                            },
                        })
                        .map_err(defect_chain)?;
                }
            }
            self.wake(id, Scope::Input);
            let children = store::children(&self.app.db, id).map_err(defect)?;
            for child_id in children {
                let Ok(child) = self.session(&child_id) else {
                    continue;
                };
                if child.location.directory != session.location.directory
                    || child.location.workspace_id != session.location.workspace_id
                {
                    continue;
                }
                let child_body = api::SessionMoveBody {
                    directory: dir_s.clone(),
                    delivery: body.delivery,
                };
                if let Err(e) = self.move_session_from(&child.id, child_body, false).await {
                    tracing::warn!(sessionID = %child.id, error = ?e, "session move did not reach child");
                }
            }
            Ok((running && self.locations.activating(&dir_s)).then_some(dir_s))
        })
    }

    pub async fn instruction_list(
        &self,
        id: &str,
    ) -> Result<Vec<api::InstructionEntryInfo>, ApiError> {
        self.session(id)?;
        store::instruction_entries(&self.app.db, id, false)
            .map_err(defect)?
            .into_iter()
            .map(|(key, value, _)| {
                from_json(json!({"key": key, "value": value.unwrap_or(Value::Null)}))
            })
            .collect()
    }

    pub async fn instruction_put(&self, id: &str, key: &str, value: Value) -> Result<(), ApiError> {
        self.session(id)?;
        const MAX: i64 = 256 * 1024;
        let actual = value.to_string().len() as i64;
        if actual > MAX {
            return Err(ApiError::instruction_entry_too_large(
                actual,
                MAX,
                format!("Instruction entry value is {actual} bytes; the limit is {MAX} bytes"),
            ));
        }
        store::instruction_put(&self.app.db, id, key, &value).map_err(defect)
    }

    pub async fn instruction_remove(&self, id: &str, key: &str) -> Result<(), ApiError> {
        self.session(id)?;
        store::instruction_remove(&self.app.db, id, key).map_err(defect)
    }

    pub fn set_environment(
        &self,
        id: &str,
        variables: IndexMap<String, String>,
    ) -> Result<(), ApiError> {
        self.session(id)?;
        self.app
            .environments
            .lock()
            .insert(id.to_string(), variables.into_iter().collect());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::expand_move_home;
    use std::path::Path;

    #[test]
    fn expands_windows_home_prefixes_without_changing_other_paths() {
        let home = Path::new("C:\\Users\\opencode-rs");
        assert_eq!(expand_move_home("~", home, true), home);
        assert_eq!(
            expand_move_home("~\\projects\\opencode-rs", home, true),
            home.join("projects").join("opencode-rs")
        );
        assert_eq!(
            expand_move_home("~\\projects\\opencode-rs", home, false),
            Path::new("~\\projects\\opencode-rs")
        );
    }
}
