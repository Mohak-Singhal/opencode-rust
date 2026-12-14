//! Listing, creating, updating, reading, and removing artifacts.

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use super::{
    AuthorizeFn, CreateInput, Error, Info, MANIFEST_FILE, Service, UpdateInput, file_map, lock_for,
    view_url,
};
use crate::artifact::bundle::{normalize_files, read_bundle, read_manifest, within};
use crate::artifact::files::{inline_files, read_directory_files, snapshot_entry};
use crate::artifact::publish::{PublishCall, js_trim, require_support};
use crate::artifact::store::{Row, delete_row, insert_row, list_rows, update_row};

impl<'a> Service<'a> {
    /// `list({sessionID?, provider?})`: newest update first.
    pub fn list(
        &self,
        session_id: Option<&str>,
        provider: Option<&str>,
    ) -> Result<Vec<Info>, Error> {
        self.require_enabled()?;
        self.check_session(session_id)?;
        Ok(
            list_rows(&self.app.db, self.project_id(), session_id, provider)?
                .iter()
                .map(Row::to_info)
                .collect(),
        )
    }

    pub fn info(&self, id: &str) -> Result<Info, Error> {
        self.require_enabled()?;
        Ok(self.require_record(id)?.to_info())
    }

    /// `create` without an authorize hook (the HTTP routes).
    pub async fn create(&self, input: CreateInput) -> Result<Info, Error> {
        self.create_with(input, None).await
    }

    pub async fn create_with(
        &self,
        input: CreateInput,
        authorize: Option<AuthorizeFn>,
    ) -> Result<Info, Error> {
        self.require_enabled()?;
        self.check_session(input.session_id.as_deref())?;
        let title = js_trim(&input.title).to_string();
        if title.is_empty() {
            return Err(Error::invalid("Artifact title must not be empty", "title"));
        }
        let files = normalize_files(input.files)?;
        let bundle = read_bundle(&files, input.entry.as_deref(), None)?;
        let registry = self.registry().await;
        let provider = self.resolve_provider(&registry, input.provider.as_deref())?;
        let visibility = input
            .visibility
            .clone()
            .unwrap_or_else(|| provider.default_audience.clone());
        require_support(
            &registry,
            &provider,
            &bundle.needs,
            &visibility,
            input.visibility.as_deref(),
        )?;
        let id = oc_schema::id::ascending("art");
        let destination = self
            .provider_destination(&provider, &id, &title, None)
            .await?;
        self.authorize(&provider, &destination, &visibility, &authorize)
            .await?;
        let published = self
            .provider_publish(
                &provider,
                true,
                &PublishCall {
                    id: &id,
                    title: &title,
                    visibility: &visibility,
                    destination: &destination,
                    session_id: input.session_id.as_deref(),
                    receipt: None,
                },
                &bundle,
            )
            .await?;
        self.save_snapshot(&id, &bundle.published).await?;
        let now = oc_schema::id::now_ms() as i64;
        let row = Row {
            id: id.clone(),
            project_id: self.project_id().to_string(),
            session_id: input.session_id.clone(),
            directory: self.key().to_string(),
            provider: provider.id.clone(),
            title,
            entry: bundle.entry.clone(),
            url: published.url.unwrap_or_else(|| view_url(&id)),
            visibility: Some(visibility),
            destination: Some(destination),
            manifest: bundle.manifest.clone(),
            receipt: published.receipt,
            created: now,
            updated: now,
        };
        insert_row(&self.app.db, &row)?;
        Ok(row.to_info())
    }

    /// `update` without an authorize hook (the HTTP routes).
    pub async fn update(&self, id: &str, input: UpdateInput) -> Result<Info, Error> {
        self.update_with(id, input, None).await
    }

    pub async fn update_with(
        &self,
        id: &str,
        input: UpdateInput,
        authorize: Option<AuthorizeFn>,
    ) -> Result<Info, Error> {
        self.require_enabled()?;
        self.check_session(input.session_id.as_deref())?;
        let existing = self.require_record(id)?;
        let title = match &input.title {
            None => existing.title.clone(),
            Some(t) => js_trim(t).to_string(),
        };
        if title.is_empty() {
            return Err(Error::invalid("Artifact title must not be empty", "title"));
        }
        let supplied = normalize_files(input.files)?;
        // Files a read leaves out (binary, or past its limits) can't be sent back, so they stay
        // unless replaced. Only public assets carry over, and only into the same layout, so a
        // private file never becomes public.
        let previous: Vec<(String, Vec<u8>)> = if input.complete {
            Vec::new()
        } else {
            let _permit = lock_for(id)
                .acquire_owned()
                .await
                .map_err(|_| Error::Defect("artifact write lock closed".into()))?;
            read_directory_files(&self.item_dir(id))
        };
        let omitted: HashSet<String> = inline_files(&previous, &snapshot_entry(&existing))
            .1
            .into_iter()
            .map(|(p, _)| p)
            .collect();
        let assets = existing.manifest.assets.clone();
        let same_layout = match file_map(&supplied, MANIFEST_FILE) {
            None => file_map(&previous, MANIFEST_FILE).is_none(),
            Some(manifest) => {
                file_map(&previous, MANIFEST_FILE).is_some()
                    && assets.is_some()
                    && read_manifest(manifest)?.manifest.assets == assets
            }
        };
        let mut files: Vec<(String, Vec<u8>)> = previous
            .iter()
            .filter(|(path, _)| {
                same_layout
                    && omitted.contains(path)
                    && assets
                        .as_deref()
                        .is_none_or(|a| path.starts_with(&format!("{a}/")))
            })
            .cloned()
            .collect();
        for entry in supplied {
            match files.iter_mut().find(|(p, _)| *p == entry.0) {
                Some(slot) => slot.1 = entry.1,
                None => files.push(entry),
            }
        }
        let bundle = read_bundle(&files, input.entry.as_deref(), Some(&existing.entry))?;
        let registry = self.registry().await;
        let provider = self.resolve_provider(&registry, Some(&existing.provider))?;
        // Only a create picks the audience, so an update never publishes wider than the artifact was.
        let visibility = existing
            .visibility
            .clone()
            .unwrap_or_else(|| provider.default_audience.clone());
        require_support(
            &registry,
            &provider,
            &bundle.needs,
            &visibility,
            Some(&visibility),
        )?;
        let destination = self.require_destination(&provider, &existing).await?;
        self.authorize(&provider, &destination, &visibility, &authorize)
            .await?;
        let session_id = input
            .session_id
            .clone()
            .or_else(|| existing.session_id.clone());
        let published = self
            .provider_publish(
                &provider,
                false,
                &PublishCall {
                    id,
                    title: &title,
                    visibility: &visibility,
                    destination: &destination,
                    session_id: session_id.as_deref(),
                    receipt: existing.receipt.as_ref(),
                },
                &bundle,
            )
            .await?;
        self.save_snapshot(id, &bundle.published).await?;
        let now = oc_schema::id::now_ms() as i64;
        let row = Row {
            session_id,
            title,
            entry: bundle.entry.clone(),
            url: published.url.unwrap_or_else(|| existing.url.clone()),
            visibility: Some(visibility),
            destination: Some(destination),
            manifest: bundle.manifest.clone(),
            receipt: published.receipt.or_else(|| existing.receipt.clone()),
            updated: now,
            ..existing
        };
        update_row(&self.app.db, &row)?;
        Ok(row.to_info())
    }

    /// `get(id)`: metadata and file contents (`Artifact.Content`).
    pub async fn get(&self, id: &str) -> Result<Value, Error> {
        self.require_enabled()?;
        let existing = self.require_record(id)?;
        let registry = self.registry().await;
        let provider = registry.get(&existing.provider).cloned();
        // A live copy pinned elsewhere is another artifact, so read the snapshot instead.
        let read_live = match &provider {
            Some(p) if self.has_read(p) => {
                if existing.destination.is_none() {
                    // A destination pinned only once the provider reads it there (see
                    // `require_destination`); here a live read is attempted and its failure is
                    // handled by the snapshot fallback below.
                    true
                } else {
                    match self
                        .provider_destination(
                            p,
                            &existing.id,
                            &existing.title,
                            existing.receipt.as_ref(),
                        )
                        .await
                    {
                        Ok(destination) => {
                            existing.destination.as_deref() == Some(destination.as_str())
                        }
                        Err(_) => false,
                    }
                }
            }
            _ => false,
        };
        // An artifact migrated from KV has no snapshot unless its provider was local.
        if !read_live && !self.snapshot_exists(id).await {
            return Err(Error::ProviderNotFound(existing.provider.clone()));
        }
        let snapshot: Vec<(String, Vec<u8>)> = {
            let _permit = lock_for(id)
                .acquire_owned()
                .await
                .map_err(|_| Error::Defect("artifact write lock closed".into()))?;
            read_directory_files(&self.item_dir(id))
        };
        // A host serves only public assets, so the live copy replaces those and keeps
        // artifact.json and server files.
        let (merged, live_used): (Vec<(String, Vec<u8>)>, bool) = if read_live {
            let provider = provider.expect("read_live implies a provider");
            match self.provider_read(&provider, &existing).await {
                Ok(live) => {
                    let assets = existing.manifest.assets.clone();
                    let has_manifest = file_map(&snapshot, MANIFEST_FILE).is_some();
                    let mut out: Vec<(String, Vec<u8>)> = snapshot
                        .iter()
                        .filter(|(path, _)| {
                            has_manifest && assets.as_deref().is_none_or(|a| !within(a, path))
                        })
                        .cloned()
                        .collect();
                    for (path, bytes) in live {
                        let key = match &assets {
                            Some(a) => format!("{a}/{path}"),
                            None => path,
                        };
                        match out.iter_mut().find(|(p, _)| *p == key) {
                            Some(slot) => slot.1 = bytes,
                            None => out.push((key, bytes)),
                        }
                    }
                    self.save_snapshot(id, &out).await?;
                    (out, true)
                }
                Err(error) => {
                    // The snapshot stands in for a host that can no longer be read, unless
                    // there is no snapshot at all.
                    if snapshot.is_empty() && !self.snapshot_exists(id).await {
                        return Err(error);
                    }
                    (snapshot, false)
                }
            }
        } else {
            (snapshot, false)
        };
        let (files, omitted) = inline_files(&merged, &snapshot_entry(&existing));
        Ok(json!({
            "info": existing.to_info(),
            "files": files
                .into_iter()
                .map(|(k, v)| (k, Value::String(v)))
                .collect::<Map<String, Value>>(),
            "omitted": omitted
                .into_iter()
                .map(|(p, n)| (p, json!(n)))
                .collect::<Map<String, Value>>(),
            "source": if live_used { "live" } else { "snapshot" },
        }))
    }

    pub async fn remove(&self, id: &str) -> Result<(), Error> {
        self.require_enabled()?;
        let existing = self.require_record(id)?;
        let registry = self.registry().await;
        let provider = self.resolve_provider(&registry, Some(&existing.provider))?;
        self.require_destination(&provider, &existing).await?;
        self.provider_delete(&provider, &existing).await?;
        {
            let _permit = lock_for(id)
                .acquire_owned()
                .await
                .map_err(|_| Error::Defect("artifact write lock closed".into()))?;
            match tokio::fs::remove_dir_all(self.item_dir(id)).await {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(Error::Defect(e.to_string())),
            }
        }
        delete_row(&self.app.db, id)
    }
}
