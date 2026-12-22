//! Data sync: running store effects, background jobs, and fetching sessions, messages, pending items, and catalogs.

use super::App;
use crate::api::types::{Message, ModelRef};
use crate::store::{Catalog, Effect};

impl App {
    pub fn run_effects(&mut self, fx: Vec<Effect>) {
        for e in fx {
            match e {
                Effect::SessionSync(id) => self.fetch_session(&id),
                Effect::MessagesSync(id) => self.fetch_messages(&id),
                Effect::PendingSync(id) => self.fetch_pending(&id),
                Effect::ActiveSync => {
                    let c = self.client.clone();
                    self.spawn(async move { c.session_active().await }, |app, r| {
                        if let Ok(v) = r {
                            app.store.apply_active(&v);
                            // Sessions created before this connection (while disconnected, or before the client
                            // started) never delivered `session.created`; without their info a running child never
                            // joins its root's family.
                            let missing: Vec<String> = app
                                .store
                                .active
                                .iter()
                                .filter(|(id, running)| {
                                    **running && app.store.session(id).is_none()
                                })
                                .map(|(id, _)| id.clone())
                                .collect();
                            for id in missing {
                                app.fetch_session(&id);
                            }
                            app.dirty = true;
                        }
                    });
                }
                Effect::LocationSync => self.sync_location(),
                Effect::JobSync(root) => self.list_jobs(root),
                Effect::Catalog(dir, cat) => self.fetch_catalog(&dir, cat),
                Effect::MessageGet(sid, mid) => {
                    let c = self.client.clone();
                    self.spawn(
                        async move { c.message_get_refs(&sid, &mid).await.map(|v| (sid, v)) },
                        |app, r| {
                            if let Ok((sid, v)) = r
                                && let Some(m) = Message::from_value(v)
                            {
                                let list = app.store.messages.entry(sid).or_default();
                                match list.iter().position(|x| x.id == m.id) {
                                    Some(i) => list[i] = m,
                                    None => list.push(m),
                                }
                                app.dirty = true;
                            }
                        },
                    );
                }
            }
        }
    }

    /// `data.job.sync(rootID)`: the running jobs of a session tree (the session route syncs its root's tree once the
    /// session is loaded). A failed list is not retried until the next sync.
    pub fn sync_jobs(&mut self, root: &str) {
        if self.store.job_sync_start(root) {
            self.list_jobs(root.to_string());
        }
    }

    /// Request a tree's job list started by [`Store::job_sync_start`].
    fn list_jobs(&mut self, root: String) {
        let c = self.client.clone();
        let sid = root.clone();
        self.spawn(
            async move { c.job_list_running(&sid).await },
            move |app, r| {
                let again = match r {
                    Ok(list) => app.store.apply_job_list(&root, Some(list)),
                    Err(e) => {
                        let again = app.store.apply_job_list(&root, None);
                        app.evict_missing(&e);
                        again
                    }
                };
                if again {
                    app.sync_jobs(&root);
                }
                app.dirty = true;
            },
        );
    }

    /// `evictMissing`: a `SessionNotFound` answer marks the session deleted. `true` when it did.
    fn evict_missing(&mut self, e: &anyhow::Error) -> bool {
        let Some(id) = crate::api::session_not_found(e) else {
            return false;
        };
        self.store.mark_deleted(&id);
        self.dirty = true;
        true
    }

    pub fn fetch_session(&mut self, id: &str) {
        let c = self.client.clone();
        let id = id.to_string();
        let started = self.store.deletion_epoch;
        self.spawn(async move { c.session_get(&id).await }, move |app, r| {
            let info = match r {
                Ok(info) => info,
                Err(e) => {
                    app.evict_missing(&e);
                    return;
                }
            };
            // A session deleted while this was in flight stays deleted.
            if !app.store.deleted_since(&info.id, started) {
                let id = info.id.clone();
                app.store.outbox.remove(&info.id);
                app.store.remember(info);
                if app.session_id().is_some() {
                    app.epilogue_update();
                }
                // The route's session is synced: its tree's jobs follow.
                if app.session_id() == Some(id.as_str()) {
                    let root = app.store.root(&id);
                    app.sync_jobs(&root);
                }
                app.dirty = true;
            }
        });
    }

    pub fn fetch_messages(&mut self, id: &str) {
        let c = self.client.clone();
        let sid = id.to_string();
        let started = self.store.deletion_epoch;
        self.spawn(
            async move { c.messages_refs(&sid, 100, None).await.map(|p| (sid, p)) },
            move |app, r| {
                let r = r.inspect_err(|e| {
                    app.evict_missing(e);
                });
                if let Ok((sid, page)) = r
                    && !app.store.deleted_since(&sid, started)
                {
                    let msgs: Vec<Message> = page
                        .data
                        .into_iter()
                        .filter_map(Message::from_value)
                        .collect();
                    app.store.apply_messages(&sid, msgs, page.cursor.next);
                    app.dirty = true;
                }
            },
        );
    }

    pub fn fetch_older(&mut self, id: &str) {
        let Some(Some(cursor)) = self.store.message_cursor.get(id).cloned() else {
            return;
        };
        let c = self.client.clone();
        let sid = id.to_string();
        self.store.message_cursor.insert(sid.clone(), None);
        self.spawn(
            async move {
                c.messages_refs(&sid, 100, Some(&cursor))
                    .await
                    .map(|p| (sid, p))
            },
            |app, r| {
                if let Ok((sid, page)) = r {
                    let msgs: Vec<Message> = page
                        .data
                        .into_iter()
                        .filter_map(Message::from_value)
                        .collect();
                    app.store.prepend_messages(&sid, msgs, page.cursor.next);
                    app.dirty = true;
                }
            },
        );
    }

    pub fn fetch_pending(&mut self, id: &str) {
        let c = self.client.clone();
        let sid = id.to_string();
        let started = self.store.deletion_epoch;
        self.spawn(
            async move { c.inbox_refs(&sid).await.map(|p| (sid, p)) },
            move |app, r| {
                let r = r.inspect_err(|e| {
                    app.evict_missing(e);
                });
                if let Ok((sid, items)) = r
                    && !app.store.deleted_since(&sid, started)
                {
                    app.store.apply_pending(&sid, items);
                    app.dirty = true;
                }
            },
        );
    }

    /// Load everything a session view needs.
    pub fn sync_session(&mut self, id: &str) {
        if id == "dummy" {
            return;
        }
        if !self.store.loaded.contains(&format!("session:{id}")) {
            self.fetch_session(id);
        } else {
            // The route's session is loaded: sync its tree's jobs (`data.job.sync(data.session.root(sessionID))`).
            let root = self.store.root(id);
            self.sync_jobs(&root);
        }
        if !self.store.loaded.contains(&format!("session.message:{id}")) {
            self.store.loaded.insert(format!("session.message:{id}"));
            self.fetch_messages(id);
        }
        if !self.store.loaded.contains(&format!("session.pending:{id}")) {
            self.store.loaded.insert(format!("session.pending:{id}"));
            self.fetch_pending(id);
        }
        // Children (family): every direct subagent, paged 200 at a time, so a root's family cost
        // counts all of them. Then permissions/forms.
        let started = self.store.deletion_epoch;
        let c = self.client.clone();
        let sid = id.to_string();
        self.spawn(
            async move {
                let mut all = Vec::new();
                let mut page = c
                    .session_list(&[
                        ("parentID", sid.clone()),
                        ("order", "desc".into()),
                        ("limit", "200".into()),
                    ])
                    .await?;
                loop {
                    let full = page.data.len() >= 200;
                    let next = page.cursor.next.clone();
                    all.extend(page.data);
                    match next.filter(|_| full) {
                        Some(cursor) => {
                            page = c
                                .session_list(&[("cursor", cursor), ("limit", "200".into())])
                                .await?
                        }
                        None => break,
                    }
                }
                Ok(all)
            },
            move |app, r| {
                if let Ok(list) = r {
                    for s in list {
                        if !app.store.deleted_since(&s.id, started) {
                            app.store.remember(s);
                        }
                    }
                    app.dirty = true;
                }
            },
        );
        let c = self.client.clone();
        let sid = id.to_string();
        self.spawn(
            async move { c.session_permissions(&sid).await.map(|p| (sid, p)) },
            move |app, r| {
                let r = r.inspect_err(|e| {
                    app.evict_missing(e);
                });
                if let Ok((sid, list)) = r
                    && !app.store.deleted_since(&sid, started)
                    && !list.is_empty()
                {
                    let entry = app.store.permissions.entry(sid).or_default();
                    for p in list {
                        if !entry.iter().any(|x| x.id == p.id) {
                            entry.push(p);
                        }
                    }
                    app.dirty = true;
                }
            },
        );
        let c = self.client.clone();
        let sid = id.to_string();
        self.spawn(
            async move { c.session_forms(&sid).await.map(|p| (sid, p)) },
            move |app, r| {
                let r = r.inspect_err(|e| {
                    app.evict_missing(e);
                });
                if let Ok((sid, list)) = r
                    && !app.store.deleted_since(&sid, started)
                    && !list.is_empty()
                {
                    let entry = app.store.forms.entry(sid).or_default();
                    for f in list {
                        if !entry.iter().any(|(x, _)| x.id == f.id) {
                            entry.push((f, None));
                        }
                    }
                    app.dirty = true;
                }
            },
        );
    }

    pub fn sync_location(&mut self) {
        let dir = self.location_dir();
        self.sync_location_info(dir);
        let dir = self.location_dir();
        for cat in [
            Catalog::Agents,
            Catalog::Models,
            Catalog::Providers,
            Catalog::Commands,
            Catalog::Skills,
            Catalog::Mcp,
            Catalog::References,
            Catalog::Vcs,
            Catalog::Shells,
            Catalog::Integrations,
        ] {
            self.fetch_catalog(&dir, cat);
        }
        let c = self.client.clone();
        let d2 = dir.clone();
        self.spawn(async move { c.default_model(Some(&d2)).await }, |app, r| {
            if let Ok(Some(m)) = r {
                app.default_model = Some(ModelRef {
                    provider_id: m.provider_id,
                    id: m.id,
                    variant: None,
                });
                app.dirty = true;
            }
        });
        let c = self.client.clone();
        let d2 = dir.clone();
        self.spawn(async move { c.forms(Some(&d2)).await }, |app, r| {
            if let Ok(list) = r {
                for f in list {
                    let entry = app.store.forms.entry(f.session_id.clone()).or_default();
                    if !entry.iter().any(|(x, _)| x.id == f.id) {
                        entry.push((f, None));
                    }
                }
                app.dirty = true;
            }
        });
        let c = self.client.clone();
        self.spawn(async move { c.permissions(Some(&dir)).await }, |app, r| {
            if let Ok(list) = r {
                for p in list {
                    let entry = app
                        .store
                        .permissions
                        .entry(p.session_id.clone())
                        .or_default();
                    if !entry.iter().any(|x| x.id == p.id) {
                        entry.push(p);
                    }
                }
                app.dirty = true;
            }
        });
    }

    pub fn fetch_catalog(&mut self, dir: &str, cat: Catalog) {
        self.store.mark_requested(dir, cat);
        let c = self.client.clone();
        let d = dir.to_string();
        macro_rules! fetch {
            ($call:ident, $field:ident) => {{
                let d2 = d.clone();
                self.spawn(async move { c.$call(Some(&d2)).await }, move |app, r| {
                    if let Ok(v) = r {
                        app.store.location_mut(&d).$field = Some(v);
                        app.dirty = true;
                    }
                });
            }};
        }
        match cat {
            Catalog::Agents => fetch!(agents, agents),
            Catalog::Models => fetch!(models, models),
            Catalog::Providers => fetch!(providers, providers),
            Catalog::Commands => fetch!(commands, commands),
            Catalog::Skills => fetch!(skills, skills),
            Catalog::Mcp => fetch!(mcp, mcp),
            Catalog::References => fetch!(references, references),
            Catalog::Integrations => {
                let d2 = d.clone();
                self.spawn(
                    async move { c.integrations(Some(&d2)).await },
                    move |app, r| {
                        if let Ok(v) = r {
                            app.store.location_mut(&d).integrations = Some(v);
                            app.integration_catalog_changed(&d);
                            app.dirty = true;
                        }
                    },
                );
            }
            Catalog::Vcs => fetch!(vcs, vcs),
            Catalog::UsageLimits => {
                let d2 = d.clone();
                self.spawn(
                    async move { c.usage_limits(Some(&d2)).await },
                    move |app, r| {
                        // A failed load keeps what was loaded before (`load` swallows errors).
                        if let Ok(v) = r {
                            app.store.location_mut(&d).usage_limits = Some(v);
                            app.usage_limits_changed();
                            app.dirty = true;
                        }
                    },
                );
            }
            Catalog::Shells => {
                let d2 = d.clone();
                self.spawn(
                    async move { c.shell_list(Some(&d2)).await },
                    move |app, r| {
                        if let Ok(v) = r {
                            app.store.location_mut(&d).shells =
                                v.into_iter().filter(|s| s.status == "running").collect();
                            app.dirty = true;
                        }
                    },
                );
            }
        }
    }
}
