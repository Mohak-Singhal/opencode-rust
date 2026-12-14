//! Project persistence: rows, listing, idle sweep, activity throttle and the durable `worktree.resolved` event.
//! (`project.ts` persist/list/update/activate, `project/sql.ts` upsertProject)

use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use super::{GLOBAL, Resolved, Vcs, find_vcs, resolve};
use crate::bus::Bus;

pub fn project_json(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    let icon_url: Option<String> = r.get("icon_url")?;
    let icon_override: Option<String> = r.get("icon_url_override")?;
    let icon_color: Option<String> = r.get("icon_color")?;
    let mut info = serde_json::Map::new();
    info.insert("id".into(), json!(r.get::<_, String>("id")?));
    info.insert("canonical".into(), json!(r.get::<_, String>("worktree")?));
    if let Some(v) = r.get::<_, Option<String>>("vcs")? {
        info.insert("vcs".into(), json!(v));
    }
    if let Some(v) = r.get::<_, Option<String>>("name")? {
        info.insert("name".into(), json!(v));
    }
    if icon_url.is_some() || icon_override.is_some() || icon_color.is_some() {
        let mut icon = serde_json::Map::new();
        if let Some(v) = icon_url {
            icon.insert("url".into(), json!(v));
        }
        if let Some(v) = icon_override {
            icon.insert("override".into(), json!(v));
        }
        if let Some(v) = icon_color {
            icon.insert("color".into(), json!(v));
        }
        info.insert("icon".into(), Value::Object(icon));
    }
    if let Some(v) = r.get::<_, Option<String>>("commands")?
        && let Ok(c) = serde_json::from_str::<Value>(&v)
    {
        info.insert("commands".into(), c);
    }
    let mut time = json!({"created": r.get::<_, i64>("time_created")?, "updated": r.get::<_, i64>("time_updated")?, "active": r.get::<_, i64>("time_active")?});
    if let Some(archived) = r.get::<_, Option<i64>>("time_archived")? {
        time["archived"] = json!(archived);
    }
    info.insert("time".into(), time);
    let sandboxes: String = r.get("sandboxes")?;
    info.insert(
        "sandboxes".into(),
        serde_json::from_str(&sandboxes).unwrap_or(json!([])),
    );
    Ok(Value::Object(info))
}

pub fn get(bus: &Bus, id: &str) -> anyhow::Result<Option<Value>> {
    bus.db().with(|c| {
        c.query_row("SELECT * FROM project WHERE id = ?", [id], project_json)
            .optional()
    })
}

/// `Project.list`: archived Projects are left out unless `archived` is true.
pub fn list(bus: &Bus, archived: bool) -> anyhow::Result<Vec<Value>> {
    let filter = if archived {
        ""
    } else {
        " WHERE time_archived IS NULL"
    };
    bus.db().with(|c| {
        let mut s = c.prepare(&format!(
            "SELECT * FROM project{filter} ORDER BY time_active DESC, id ASC"
        ))?;

        s.query_map([], project_json)?.collect()
    })
}

/// How long a Project must be idle (no update, no activity) before the sweep looks at it, and how often the
/// sweep runs (`SWEEP_INTERVAL`).
pub const SWEEP_INTERVAL_MS: i64 = 60 * 60 * 1000;

/// `Project.sweep`: archive idle Projects whose known directories are all gone. When the canonical directory is
/// gone but another main checkout survives, the Project moves there instead; surviving linked worktrees alone
/// leave it untouched. Each change publishes `project.updated`. Unreadable paths count as present.
pub fn sweep(bus: &Bus) -> anyhow::Result<()> {
    let db = bus.db();
    let cutoff = oc_schema::id::now_ms() as i64 - SWEEP_INTERVAL_MS;
    const IDLE: &str = "time_archived IS NULL AND time_updated < ?1 AND time_active < ?1";
    let projects: Vec<(String, String)> = db.with(|c| {
        let mut s = c.prepare(&format!(
            "SELECT id, worktree FROM project WHERE {IDLE} AND id <> ?2"
        ))?;
        s.query_map(params![cutoff, GLOBAL], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect()
    })?;
    if projects.is_empty() {
        return Ok(());
    }
    let worktrees: Vec<(String, String, Option<String>)> = db.with(|c| {
        let mut s = c.prepare("SELECT project_id, directory, strategy FROM worktree")?;
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect()
    })?;
    let exists = |directory: &str| Path::new(directory).try_exists().unwrap_or(true);
    for (id, canonical) in projects {
        if exists(&canonical) {
            continue;
        }
        let surviving: Vec<&(String, String, Option<String>)> = worktrees
            .iter()
            .filter(|(project, directory, _)| {
                *project == id && *directory != canonical && exists(directory)
            })
            .collect();
        // Linked worktrees carry a strategy; only another main checkout can become the canonical directory.
        let main = surviving.iter().find(|(_, _, strategy)| strategy.is_none());
        if main.is_none() && !surviving.is_empty() {
            continue;
        }
        let now = oc_schema::id::now_ms() as i64;
        let row = db.with(|c| match main {
            Some((_, directory, _)) => c
                .query_row(
                    &format!("UPDATE project SET worktree = ?3, time_updated = ?4 WHERE id = ?2 AND {IDLE} RETURNING *"),
                    params![cutoff, id, directory, now],
                    project_json,
                )
                .optional(),
            None => c
                .query_row(
                    &format!("UPDATE project SET time_archived = ?3 WHERE id = ?2 AND {IDLE} RETURNING *"),
                    params![cutoff, id, now],
                    project_json,
                )
                .optional(),
        })?;
        if let Some(info) = row {
            bus.publish("project.updated", info, None);
        }
    }
    Ok(())
}

fn contains(parent: &Path, child: &Path) -> bool {
    child.starts_with(parent)
}

/// `Project.activate`'s throttle: when each project last recorded activity.
#[derive(Default)]
pub struct Activity(parking_lot::Mutex<std::collections::HashMap<String, std::time::Instant>>);

/// How often `Project.activate` records activity per project.
pub const ACTIVATE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// `Project.activate`: records the project's activity (`time_active`) at most once per minute and announces the
/// updated row (`project.updated`, carrying `location` when it runs inside a Location's scope).
pub fn activate(
    bus: &Bus,
    activity: &Activity,
    project_id: &str,
    location: Option<oc_schema::types::LocationRef>,
) {
    {
        let mut activated = activity.0.lock();
        let now = std::time::Instant::now();
        if activated
            .get(project_id)
            .is_some_and(|t| now.duration_since(*t) < ACTIVATE_INTERVAL)
        {
            return;
        }
        activated.insert(project_id.to_string(), now);
    }
    let now = oc_schema::id::now_ms() as i64;
    let updated = bus
        .db()
        .with(|c| {
            c.execute(
                "UPDATE project SET time_active = ? WHERE id = ?",
                params![now, project_id],
            )
        })
        .unwrap_or(0);
    if updated > 0
        && let Ok(Some(info)) = get(bus, project_id)
    {
        bus.publish("project.updated", info, location);
    }
}

/// Resolve + persist (`Project.resolve`).
pub async fn resolve_and_persist(bus: &Bus, input: &Path) -> anyhow::Result<Resolved> {
    let project = resolve(input).await;
    persist(bus, &project)?;
    Ok(project)
}

pub fn persist(bus: &Bus, project: &Resolved) -> anyhow::Result<()> {
    let db = bus.db();
    let now = oc_schema::id::now_ms() as i64;
    let canonical = project.canonical.display().to_string();
    let vcs = project.vcs.as_ref().map(|v| v.kind());
    let previous: Option<String> = db.with(|c| {
        c.query_row(
            "SELECT worktree FROM project WHERE id = ?",
            [&project.id],
            |r| r.get(0),
        )
        .optional()
    })?;
    db.with(|c| match vcs {
        Some(v) => c.execute(
            "INSERT INTO project (id, worktree, vcs, sandboxes, time_created, time_updated) VALUES (?1, ?2, ?3, '[]', ?4, ?4) ON CONFLICT(id) DO UPDATE SET vcs = ?3 WHERE vcs IS NULL OR vcs <> ?3",
            params![project.id, canonical, v, now],
        ),
        None => c.execute(
            "INSERT INTO project (id, worktree, vcs, sandboxes, time_created, time_updated) VALUES (?1, ?2, NULL, '[]', ?3, ?3) ON CONFLICT(id) DO UPDATE SET vcs = NULL WHERE vcs IS NOT NULL",
            params![project.id, canonical, now],
        ),
    })?;
    // Resolving a Project unarchives it (time_updated kept).
    let unarchived = db.with(|c| {
        c.execute(
            "UPDATE project SET time_archived = NULL WHERE id = ? AND time_archived IS NOT NULL",
            [&project.id],
        )
    })? > 0;
    // Clones share a project ID; only replace a canonical directory that is gone.
    let replaced =
        match previous.filter(|p| *p != canonical && !Path::new(p).try_exists().unwrap_or(true)) {
            Some(_) => {
                db.with(|c| {
                    c.execute(
                        "UPDATE project SET worktree = ?, time_updated = ? WHERE id = ?",
                        params![canonical, now, project.id],
                    )
                })? > 0
            }
            None => false,
        };
    if (replaced || unarchived)
        && let Some(info) = get(bus, &project.id)?
    {
        bus.publish("project.updated", info, None);
    }
    crate::project_icon::spawn_refresh(bus, &project.id);
    let Some(vcs) = &project.vcs else {
        return Ok(());
    };
    let mut directories: Vec<(PathBuf, Option<&str>)> = vec![(project.canonical.clone(), None)];
    if project.directory != project.canonical {
        directories.push((
            project.directory.clone(),
            matches!(vcs, Vcs::Git { .. }).then_some("git"),
        ));
    }
    for (directory, strategy) in directories {
        let dir_s = directory.display().to_string();
        let stored = db.with(|c| {
            c.query_row(
                "SELECT directory FROM worktree WHERE project_id = ? AND directory = ?",
                params![project.id, dir_s],
                |r| r.get::<_, String>(0),
            )
            .optional()
        })?;
        if stored.is_some() {
            continue;
        }
        let resolved = oc_util::fs::canonicalize(&directory).unwrap_or(directory.clone());
        let candidates: Vec<(String, String)> = db.with(|c| {
            let mut s = c.prepare("SELECT id, worktree FROM project WHERE vcs IS NULL AND worktree >= ?1 AND worktree <= ?1 || char(65535)")?;

            s.query_map([resolved.display().to_string()], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
        })?;
        let adopted: Vec<String> = candidates
            .into_iter()
            .filter(|(id, dir)| {
                id != &project.id
                    && contains(&resolved, Path::new(dir))
                    && find_vcs(Path::new(dir))
                        .and_then(|f| {
                            f.parent()
                                .map(|p| oc_util::fs::canonicalize(p).unwrap_or(p.to_path_buf()))
                        })
                        .is_some_and(|p| p == resolved)
            })
            .map(|(id, _)| id)
            .collect();
        worktree_resolved(
            bus,
            &project.id,
            &dir_s,
            project.previous.as_deref().unwrap_or(GLOBAL),
            &adopted,
            strategy,
        )?;
    }
    Ok(())
}

/// Durable `worktree.resolved` v1 on the project aggregate, with its projector and commit hook.
fn worktree_resolved(
    bus: &Bus,
    project_id: &str,
    directory: &str,
    previous: &str,
    adopted: &[String],
    strategy: Option<&str>,
) -> anyhow::Result<()> {
    let created = oc_schema::id::now_ms();
    let id = oc_schema::id::event();
    let seq = bus.db().immediate(|c| {
        let seq = oc_storage::projector::latest_seq(c, project_id)? + 1;
        let mut candidates: Vec<String> = Vec::new();
        for cand in std::iter::once(previous.to_string()).chain([GLOBAL.to_string()]).chain(adopted.iter().cloned()) {
            if cand != project_id && !candidates.contains(&cand) {
                candidates.push(cand);
            }
        }
        if !candidates.is_empty() {
            let placeholders = vec!["?"; candidates.len()].join(",");
            let sql = format!(
                "SELECT s.id, s.directory, s.project_id, p.worktree FROM session_v2 s JOIN project p ON s.project_id = p.id WHERE s.project_id IN ({placeholders}) AND s.workspace_id IS NULL"
            );
            let mut s = c.prepare(&sql)?;
            let rows: Vec<(String, String, String, String)> = s
                .query_map(rusqlite::params_from_iter(candidates.iter()), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<rusqlite::Result<_>>()?;
            for (sid, dir, pid, canonical) in rows {
                let is_adopted = adopted.contains(&pid);
                if !is_adopted && !(dir.as_str() >= directory && dir.as_str() <= &format!("{directory}\u{ffff}")[..]) {
                    continue;
                }
                let d = if is_adopted { PathBuf::from(canonical) } else { PathBuf::from(&dir) };
                let Ok(rel) = d.strip_prefix(directory) else { continue };
                c.execute(
                    "UPDATE session_v2 SET project_id = ?, path = ? WHERE id = ?",
                    params![project_id, rel.display().to_string().replace('\\', "/"), sid],
                )?;
            }
        }
        c.execute(
            "INSERT INTO worktree (project_id, directory, strategy, time_created) VALUES (?, ?, ?, ?) ON CONFLICT DO NOTHING",
            params![project_id, directory, strategy, created as i64],
        )?;
        oc_storage::projector::store_seq(c, project_id, seq)?;
        Ok(seq)
    })?;
    let mut data = json!({"projectID": project_id, "directory": directory, "previous": previous});
    if !adopted.is_empty() {
        data["adopted"] = json!(adopted);
    }
    bus.broadcast(oc_schema::event::Envelope {
        id,
        created,
        metadata: None,
        kind: "worktree.resolved".into(),
        durable: Some(oc_schema::event::Durable {
            aggregate_id: project_id.into(),
            seq,
            version: 1,
        }),
        location: None,
        data,
    });
    Ok(())
}
