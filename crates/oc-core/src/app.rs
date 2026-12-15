//! The core runtime: shared services for one server process.

use std::sync::{Arc, OnceLock, Weak};

use parking_lot::RwLock;
use rusqlite::params;
use serde_json::Value;

use oc_schema::types::{Effect, PermissionRule, Ruleset};
use oc_storage::Database;
use oc_util::Global;

use crate::agent::Agents;
use crate::bus::Bus;
use crate::coordinator::Coordinator;
use crate::permission::{PermissionContext, Permissions};
use crate::session::Sessions;

pub struct App {
    pub global: Arc<Global>,
    pub db: Database,
    pub bus: Bus,
    pub sessions: Sessions,
    pub permissions: Arc<Permissions>,
    pub agents: Arc<RwLock<Agents>>,
    pub coordinator: OnceLock<Coordinator>,
    pub jobs: Arc<crate::job::Jobs>,
    pub forms: crate::form::Forms,
    pub ptys: crate::pty::Ptys,
    /// `SessionEnvironment`: full replacement environments per session.
    pub environments: Arc<
        parking_lot::Mutex<
            std::collections::HashMap<String, std::collections::HashMap<String, String>>,
        >,
    >,
    /// Content-addressed blob store (uploaded images, generated video, attachments).
    pub blobs: crate::blob::store::BlobStore,
    /// `experimental.space.*`: client-defined state served to the app's database.
    pub spaces: crate::space::SpaceStore,
    /// `Machine` worker registry & remote execution drivers.
    pub machines: Arc<crate::machine::Machines>,
    /// Managed `Workspace` registry & lazy environment lifecycle.
    pub workspaces: Arc<crate::workspace::Workspaces>,
    /// Workspace driver registry (extensible by plugins/cloud providers).
    pub workspace_drivers: Arc<crate::workspace::WorkspaceDriverRegistry>,
    /// Server plugins (Bun sidecar, started on demand).
    pub plugins: Arc<crate::plugins::Plugins>,
    /// `SessionModelTransport`: per-session Responses WebSockets.
    pub model_transport: Arc<crate::model_transport::SessionModelTransport>,
    pub version: String,
    /// Well-known organization sources for config loading (set by the server, which owns the service).
    pub wellknown: OnceLock<Arc<dyn oc_config::load::WellKnown>>,
    /// `Session.move(sessionID, directory)` with steer delivery (set by the server, which owns the locations a move
    /// loads); the `opencode.session_move` tool moves sessions through it.
    pub session_mover: OnceLock<SessionMover>,
    /// Weak handle to the server's in-process router used by Code Mode `opencode://` requests.
    pub code_mode_api: parking_lot::RwLock<Option<Weak<oc_tools::host::CodeModeApiHandler>>>,
    /// `Project.activate`'s once-a-minute throttle, per project.
    pub project_activity: crate::project::Activity,
    /// MCP connections shared across this process's Locations (`McpPool`, servers with `pool: true`).
    pub mcp_pool: oc_mcp::McpPool,
    /// Values rotated or removed during this process's lifetime, retained so
    /// older output stays scrubbed (`EnvSecret` retired redactor entries).
    pub env_secret_retired:
        parking_lot::Mutex<std::collections::HashMap<String, Vec<(String, String)>>>,
    /// Per-project env-secret redactor cache, invalidated on set/remove.
    pub env_secret_redactors: parking_lot::Mutex<
        std::collections::HashMap<String, std::sync::Arc<crate::env_secret::Redactor>>,
    >,
}

impl App {
    pub fn set_code_mode_api(&self, api: Weak<oc_tools::host::CodeModeApiHandler>) {
        *self.code_mode_api.write() = Some(api);
    }

    pub fn code_mode_api(&self) -> Option<Arc<oc_tools::host::CodeModeApiHandler>> {
        self.code_mode_api.read().as_ref().and_then(Weak::upgrade)
    }
}

/// Moves a session to an absolute directory; the error is the move's failure message.
pub type SessionMover = Arc<
    dyn Fn(String, String) -> futures::future::BoxFuture<'static, Result<(), String>> + Send + Sync,
>;

struct PermCtx {
    db: Database,
    bus: Bus,
    agents: Arc<RwLock<Agents>>,
    plugins: Arc<crate::plugins::Plugins>,
}

impl PermCtx {
    fn project_of(&self, session: Option<&str>) -> Option<String> {
        let session = session?;
        self.db
            .session_get(session)
            .ok()
            .flatten()
            .map(|s| s.project_id)
    }

    fn configured_layers(
        &self,
        session_id: &str,
        agent: Option<&str>,
    ) -> Option<(Ruleset, Ruleset)> {
        let session = self.db.session_get(session_id).ok().flatten()?;
        let agents = self.agents.read();
        let id = agent.map(str::to_string).or(session.agent.clone());
        let base = agents
            .select(id.as_deref())
            .map(|a| a.permissions.clone())
            .unwrap_or_else(crate::permission::missing_agent_permissions);
        Some((base, session.permissions.unwrap_or_default()))
    }
}

impl PermissionContext for PermCtx {
    fn configured(&self, session_id: &str, agent: Option<&str>) -> Option<Ruleset> {
        let (base, session) = self.configured_layers(session_id, agent)?;
        Some(crate::permission::merge(&[&base, &session]))
    }

    fn configured_policy(
        &self,
        session_id: &str,
        agent: Option<&str>,
    ) -> Option<crate::permission::PermissionPolicy> {
        let (base, session) = self.configured_layers(session_id, agent)?;
        Some(crate::permission::PermissionPolicy::override_rules(
            crate::permission::PermissionPolicy::from_rules(&base),
            &[session],
        ))
    }

    fn saved(&self, session_id: &str) -> Vec<PermissionRule> {
        let Some(project) = self.project_of(Some(session_id)) else {
            return vec![];
        };
        self.db
            .with(|c| {
                let mut s = c.prepare("SELECT action, resource FROM permission WHERE project_id = ? ORDER BY time_created, id")?;

                s
                    .query_map([project], |r| {
                        Ok(PermissionRule { action: r.get(0)?, resource: r.get(1)?, effect: Effect::Allow })
                    })?
                    .collect()
            })
            .unwrap_or_default()
    }

    fn save(&self, session_id: &str, action: &str, resources: &[String]) {
        let Some(project) = self.project_of(Some(session_id)) else {
            return;
        };
        let now = oc_schema::id::now_ms() as i64;
        let _ = self.db.with(|c| {
            for r in resources {
                c.execute(
                    "INSERT INTO permission (id, project_id, action, resource, time_created, time_updated) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
                    params![oc_schema::id::permission_saved(), project, action, r, now, now],
                )?;
            }
            Ok(())
        });
    }

    fn evaluate_hook(
        &self,
        session_id: &str,
        event: Value,
    ) -> futures::future::BoxFuture<'static, Value> {
        let plugins = self.plugins.clone();
        let key = plugins.session_key(session_id);
        Box::pin(async move {
            let Some(key) = key else { return event };
            let mut out = if !plugins.has_hook(&key, "permission.evaluate", None) {
                event
            } else {
                match plugins
                    .trigger(&key, "permission.evaluate", event.clone())
                    .await
                {
                    Ok(out) => out,
                    Err(error) => {
                        tracing::error!(%error, "permission.evaluate hook failed");
                        event
                    }
                }
            };
            // opencode.config.policy registers its hook last (a `post` plugin): policies deny last.
            crate::policy::evaluate(&plugins.policies_at(&key), &mut out);
            out
        })
    }

    fn publish(&self, kind: &str, data: Value) {
        let session = data
            .get("sessionID")
            .and_then(Value::as_str)
            .map(str::to_string);
        match session {
            Some(s) => {
                self.bus.publish_session_ephemeral(&s, kind, data);
            }
            None => {
                self.bus.publish(kind, data, None);
            }
        }
    }
}

impl App {
    pub fn new(global: Global, db: Database, version: impl Into<String>) -> Arc<App> {
        let version = version.into();
        let bus = Bus::new(db.clone());
        let agents = Arc::new(RwLock::new(Agents::builtin(&global.home)));
        let global = Arc::new(global);
        let plugins =
            crate::plugins::Plugins::new(global.clone(), db.clone(), bus.clone(), &version);
        let permissions = Arc::new(Permissions::new(Arc::new(PermCtx {
            db: db.clone(),
            bus: bus.clone(),
            agents: agents.clone(),
            plugins: plugins.clone(),
        })));
        let jobs = Arc::new(crate::job::Jobs::new(db.clone()));
        let machines = crate::machine::Machines::new(db.clone(), &global.data);
        let blobs = crate::blob::store::BlobStore::new(db.clone(), &global.data);
        let spaces = crate::space::SpaceStore::open(db.clone());
        let workspace_drivers = crate::workspace::WorkspaceDriverRegistry::new();
        let workspaces = crate::workspace::Workspaces::new(
            db.clone(),
            workspace_drivers.clone(),
            Default::default(),
        );
        // Single shared REPL service: Sessions forgets warm entries on revert,
        // the Engine runs cells through the same instance (leaf-1.2.2).
        let repl = crate::codemode::repl::ReplService::new(db.clone());
        let updates = bus.clone();
        let sessions = db.clone();
        jobs.on_updated(Arc::new(move |listed, located| {
            // Published where the change happened: the job's session's location, or none for a global request.
            let location = located
                .then(|| sessions.session_get(listed.session_id()).ok().flatten())
                .flatten()
                .map(|s| oc_schema::types::LocationRef {
                    directory: s.location.directory,
                    workspace_id: s.location.workspace_id,
                });
            updates.publish(
                "experimental.job.updated",
                serde_json::json!({ "info": listed.to_value() }),
                location,
            );
        }));
        Arc::new(App {
            plugins,
            global,
            sessions: Sessions::new(bus.clone(), version.clone()).with_repl(repl),
            jobs,
            forms: crate::form::Forms::new(bus.clone()),
            ptys: crate::pty::Ptys::new(bus.clone()),
            blobs,
            spaces,
            machines,
            workspaces,
            workspace_drivers,
            environments: Default::default(),
            db,
            bus,
            permissions,
            agents,
            coordinator: OnceLock::new(),
            model_transport: Arc::default(),
            version,
            wellknown: OnceLock::new(),
            session_mover: OnceLock::new(),
            code_mode_api: Default::default(),
            project_activity: Default::default(),
            mcp_pool: oc_mcp::McpPool::new(),
            env_secret_retired: Default::default(),
            env_secret_redactors: Default::default(),
        })
    }

    pub fn coordinator(&self) -> &Coordinator {
        self.coordinator.get().expect("coordinator installed")
    }
}
