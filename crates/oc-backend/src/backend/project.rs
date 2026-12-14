//! Project endpoints (`project.list`, `project.update`).

use oc_server::generated::{Project, ProjectListRequest, ProjectUpdateRequest};
use oc_server::{ApiError, RequestContext};
use serde_json::json;

use crate::engine::Engine;
use crate::util::{defect, from_json};

impl Engine {
    pub(super) async fn project_list_inherent(
        &self,
        _ctx: &RequestContext,
        req: ProjectListRequest,
    ) -> Result<Vec<Project>, ApiError> {
        // No location middleware since 2.2: listing neither boots nor unarchives the caller's project.
        oc_core::project::list(&self.app.bus, req.archived == Some(true))
            .map_err(defect)?
            .into_iter()
            .map(from_json)
            .collect()
    }

    pub(super) async fn project_update_inherent(
        &self,
        _ctx: &RequestContext,
        req: ProjectUpdateRequest,
    ) -> Result<Project, ApiError> {
        let id = req.project_id.clone();
        let not_found = || ApiError::project_not_found(&id);
        let b = req.body;
        let now = crate::util::now_ms();
        let mut sets: Vec<String> = Vec::new();
        let mut args: Vec<rusqlite::types::Value> = Vec::new();
        use rusqlite::types::Value as Sql;
        let opt = |s: &str| {
            if s.is_empty() {
                Sql::Null
            } else {
                Sql::Text(s.to_string())
            }
        };
        if let Some(c) = &b.canonical {
            sets.push("worktree = ?".into());
            args.push(Sql::Text(c.clone()));
        }
        if let Some(n) = &b.name {
            sets.push("name = ?".into());
            args.push(opt(n));
        }
        if let Some(icon) = &b.icon {
            if let Some(o) = &icon.r#override {
                sets.push("icon_url_override = ?".into());
                args.push(opt(o));
            }
            if let Some(c) = &icon.color {
                sets.push("icon_color = ?".into());
                args.push(opt(c));
            }
        }
        if let Some(commands) = &b.commands
            && let Some(start) = &commands.start
        {
            sets.push("commands = ?".into());
            args.push(if start.is_empty() {
                Sql::Null
            } else {
                Sql::Text(json!({"start": start}).to_string())
            });
        }
        sets.push("time_updated = ?".into());
        args.push(Sql::Integer(now));
        args.push(Sql::Text(id.clone()));
        let sql = format!("UPDATE project SET {} WHERE id = ?", sets.join(", "));
        let n = self
            .app
            .db
            .with(|c| c.execute(&sql, rusqlite::params_from_iter(args.iter())))
            .map_err(|_| not_found())?;
        if n == 0 {
            return Err(not_found());
        }
        let info = oc_core::project::get(&self.app.bus, &id)
            .map_err(|_| not_found())?
            .ok_or_else(not_found)?;
        self.app.bus.publish("project.updated", info.clone(), None);
        from_json(info)
    }
}
