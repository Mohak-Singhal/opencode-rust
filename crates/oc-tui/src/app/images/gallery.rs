use super::*;

impl App {
    /// The messages the media gallery shows: the visible transcript —
    /// queued pending prompts and anything at/after the revert boundary
    /// (by position) are hidden, as in the transcript itself.
    pub(in crate::app) fn gallery_messages(&self, sid: &str) -> Vec<crate::api::types::Message> {
        let all = self.store.messages(sid);
        let queued: HashSet<&str> = self
            .store
            .pending
            .get(sid)
            .map(|p| {
                p.iter()
                    .filter(|i| i.kind == "user" && i.delivery == "queue")
                    .map(|i| i.id.as_str())
                    .collect()
            })
            .unwrap_or_default();
        let boundary_pos = self
            .store
            .session(sid)
            .and_then(|s| s.revert.as_ref().map(|r| r.message_id.clone()))
            .and_then(|b| all.iter().position(|m| m.id == b));
        all.iter()
            .enumerate()
            .filter(|(at, m)| {
                !queued.contains(m.id.as_str()) && boundary_pos.is_none_or(|pos| *at < pos)
            })
            .map(|(_, m)| m.clone())
            .collect()
    }

    /// `image.preview:<n>` was clicked.
    pub(in crate::app) fn image_click(&mut self, n: &str) {
        let Some((uris, mentions, index, _is_video)) = n
            .parse::<usize>()
            .ok()
            .and_then(|n| self.image_hits.get(n).cloned())
        else {
            return;
        };
        if let Some(uri) = uris.get(index)
            && let Some(sid) = self.session_id().map(|s| s.to_string())
        {
            let visible = self.gallery_messages(&sid);
            let directory = self
                .session()
                .map(|session| session.location.directory.clone());
            let home = self.reply_home();
            let items = super::super::media::collect_media_with_reply(
                &visible,
                directory.as_deref(),
                home.as_deref(),
                &|file| self.reply_found(file),
                self.opts.local_server,
            );
            if let Some(clicked) = items
                .iter()
                .position(|item| {
                    item.uri == *uri && item.kind == super::super::media::MediaKind::Video
                })
                .map(|position| items[position].clone())
            {
                self.open_gallery(&sid, Some(clicked));
                return;
            }
        }
        if let Some(uri) = uris.get(index)
            && uri.to_ascii_lowercase().starts_with("data:video/")
        {
            let item = super::super::media::MediaItem {
                id: format!("inline:{index}"),
                kind: super::super::media::MediaKind::Video,
                mime: String::new(),
                uri: uri.clone(),
                name: None,
                path: None,
                source: None,
                directory: None,
            };
            let mut dialog = Dialog::new(
                "session-media",
                Body::Media(Box::new(super::super::media::MediaViewer::new(
                    vec![item],
                    0,
                ))),
            );
            dialog.size = Size::Large;
            self.open_dialog(dialog);
            return;
        }
        self.open_image_preview(uris, mentions, index);
    }

    /// Open the session media gallery, including video attachments and tool-produced files.
    /// Home directory for `~/` reply mentions: only when the server runs on this machine
    /// (upstream `mentioned()`), else `None` and `~/` paths never resolve.
    pub(in crate::app) fn reply_home(&self) -> Option<String> {
        if self.opts.local_server {
            dirs::home_dir()
                .map(|p| p.display().to_string())
                .filter(|s| !s.is_empty())
        } else {
            None
        }
    }

    pub(in crate::app) fn reply_found(&self, file: &str) -> bool {
        self.reply_checks.get(file) == Some(&true)
    }

    /// Starts existence checks for the videos finished replies in this session name
    /// (upstream media `checks::exists`): a found file later renders as an inline tile
    /// and joins the session gallery. Each check runs once; completion bumps
    /// `reply_epoch` so cached transcript rows re-render with the new tile.
    pub(in crate::app) fn ensure_reply_checks(&mut self, sid: &str) {
        let Some(directory) = self
            .store
            .session(sid)
            .map(|s| s.location.directory.clone())
            .filter(|d| !d.is_empty())
        else {
            return;
        };
        let home = self.reply_home();
        let mut candidates: Vec<String> = Vec::new();
        for message in self.store.messages(sid) {
            if message.kind != "assistant" || message.time.completed.is_none() {
                continue;
            }
            for content in &message.content {
                let crate::api::types::Content::Text { text, .. } = content else {
                    continue;
                };
                for (file, _) in
                    super::super::media::mentioned_videos(text, &directory, home.as_deref())
                {
                    if !candidates.contains(&file) {
                        candidates.push(file);
                    }
                }
            }
        }
        // Refresh the cached reply items when the finished-assistant fingerprint or the
        // checks epoch changed (parsing every reply text per frame would tax long sessions).
        {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            self.reply_epoch.hash(&mut h);
            for m in self.store.messages(sid) {
                if m.kind == "assistant" && m.time.completed.is_some() {
                    m.id.hash(&mut h);
                    m.rev.0.hash(&mut h);
                    m.time.completed.hash(&mut h);
                }
            }
            let fingerprint = h.finish();
            let stale = self
                .reply_cache
                .get(sid)
                .is_none_or(|(fp, _)| *fp != fingerprint);
            if stale {
                // A changed transcript asks again: stopped checks restart.
                self.reply_failures.clear();
                let home = self.reply_home();
                let items: Vec<super::super::media::MediaItem> = self
                    .store
                    .messages(sid)
                    .iter()
                    .flat_map(|m| {
                        super::super::media::reply_media(m, &directory, home.as_deref(), &|file| {
                            self.reply_found(file)
                        })
                    })
                    .collect();
                self.reply_cache
                    .insert(sid.to_string(), (fingerprint, items));
            }
        }
        let local = self.opts.local_server;
        for file in candidates {
            if self.reply_checks.contains_key(&file) {
                continue;
            }
            if let Some((failures, retry_at)) = self.reply_failures.get(&file)
                && (*failures >= 12 || *retry_at > std::time::Instant::now())
            {
                continue;
            }
            if !self.reply_running.insert(file.clone()) {
                continue;
            }
            let client = self.client.clone();
            let dir = directory.clone();
            let file_done = file.clone();
            self.spawn(
                async move {
                    // Tri-state: an error leaves the file unchecked so the next
                    // pass retries, instead of caching it as missing (upstream
                    // checks keep only answered files).
                    let found = if local {
                        match tokio::fs::metadata(&file).await {
                            Ok(md) => md.is_file(),
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                            Err(e) => anyhow::bail!(e),
                        }
                    } else {
                        let rel = file
                            .strip_prefix(dir.trim_end_matches('/'))
                            .and_then(|rest| rest.strip_prefix('/'))
                            .unwrap_or(&file);
                        let (parent, name) = match rel.rsplit_once('/') {
                            Some((p, n)) => (p.to_owned(), n.to_owned()),
                            None => (".".to_owned(), rel.to_owned()),
                        };
                        let (_, entries) = client.file_list(Some(&parent), Some(&dir)).await?;
                        entries.iter().any(|entry| {
                            entry.kind == "file"
                                && entry.path.rsplit('/').next() == Some(name.as_str())
                        })
                    };
                    anyhow::Ok(found)
                },
                move |app, result| {
                    app.reply_running.remove(&file_done);
                    match result {
                        Ok(found) => {
                            app.reply_checks.insert(file_done.clone(), found);
                            app.reply_failures.remove(&file_done);
                        }
                        Err(_) => {
                            let entry = app
                                .reply_failures
                                .entry(file_done)
                                .or_insert((0, std::time::Instant::now()));
                            entry.0 += 1;
                            let backoff = std::time::Duration::from_secs(5)
                                .saturating_mul(2u32.pow(entry.0.saturating_sub(1).min(3)));
                            entry.1 = std::time::Instant::now()
                                + backoff.min(std::time::Duration::from_secs(60));
                        }
                    }
                    app.reply_epoch += 1;
                    app.dirty = true;
                },
            );
        }
    }

    pub(in crate::app) fn view_session_media(&mut self) -> bool {
        let Some(sid) = self.session_id().map(|s| s.to_string()) else {
            return false;
        };
        self.open_gallery(&sid, None);
        true
    }

    /// Before the dialog is drawn: whether its image failed (the footer says "No preview").
    pub(in crate::app) fn prepare_image_dialog(&mut self) {
        let Some(uri) = self.dialogs.last().and_then(|d| match &d.body {
            Body::Image(p) => p.current().map(|s| s.to_string()),
            _ => None,
        }) else {
            return;
        };
        let failed = self.images.failed(&uri);
        if let Some(Body::Image(p)) = self.dialogs.last_mut().map(|d| &mut d.body) {
            p.failed = failed;
        }
    }

    /// After the dialog is drawn in `rect`: its image, `width: 100%` and `height: max(3, rows - 8)`, fitted.
    pub(in crate::app) fn draw_image_dialog(&mut self, buf: &mut Buffer, rect: Rect, area: Rect) {
        let Some(uri) = self.dialogs.last().and_then(|d| match &d.body {
            Body::Image(p) => p.current().map(|s| s.to_string()),
            _ => None,
        }) else {
            return;
        };
        let inset = crate::ui::dialog::DIALOG_INSET as u16;
        let r = Rect::new(
            rect.x + inset,
            rect.y + 3,
            rect.width.saturating_sub(inset * 2),
            images::preview_image_rows(area.height),
        )
        .intersection(rect);
        if let Some(p) = self.images.ready(&uri) {
            self.gfx.draw(buf, &p, r, Fit::Fit, r);
        }
    }

    /// Read the bytes of the images the last frame asked for (`media:` refs, `http(s):` URLs).
    pub(in crate::app) fn fetch_wanted_images(&mut self) {
        for uri in self.images.take_wanted() {
            match crate::graphics::decode::source_of(&uri) {
                Source::Media(_) => {
                    let (media, client, u) = (self.media.clone(), self.client.clone(), uri.clone());
                    self.spawn(
                        async move { media.read(&client, &u).await },
                        move |app, r| {
                            app.images
                                .resolve(&uri, r.ok().as_deref().map(|b| b.as_slice()));
                            app.dirty = true;
                        },
                    );
                }
                Source::Remote(url) => {
                    self.spawn(
                        async move {
                            let r = reqwest::get(&url).await?.error_for_status()?;
                            Ok(r.bytes().await?.to_vec())
                        },
                        move |app, r: anyhow::Result<Vec<u8>>| {
                            app.images.resolve(&uri, r.ok().as_deref());
                            app.dirty = true;
                        },
                    );
                }
                _ => self.images.resolve(&uri, None),
            }
        }
    }
}
