//! Image previews: `SessionImages` in the transcript (`session.image_preview`), the prompt's attachment previews
//! (`prompt.image_preview`) and `DialogImagePreview` (clicking a preview, or `prompt.images.view`).

use std::collections::HashSet;
use std::sync::Arc;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use serde_json::Value;

use super::{App, Toast};
use crate::graphics::Fit;
use crate::graphics::decode::{Loaded, Source};
use crate::ui::dialog::{Body, Dialog, Size};
use crate::ui::images::{self, ImagePreview, ImageRow, PREVIEW_PURPOSE, Strip};
use crate::ui::text::{Click, put};
use crate::util::locale::{self, width as sw};

/// OpenTUI's default text color, for `<text>` without `fg`.
const DEFAULT_FG: Color = Color::Rgb(255, 255, 255);

impl App {
    pub(super) fn media_pip_command(&mut self, id: &str) -> bool {
        match id {
            "media.pip.toggle" => {
                let Some(viewer) = self.pip_media.as_mut() else {
                    return false;
                };
                viewer.toggle_play();
            }
            "media.pip.close" => {
                if self.pip_media.take().is_none() {
                    return false;
                }
            }
            "media.pip.expand" => {
                let Some(pip) = self.pip_media.take() else {
                    return false;
                };
                let Some(item) = pip.items.get(pip.index).cloned() else {
                    return false;
                };
                let mut viewer = super::media::MediaViewer::new(vec![item], 0);
                viewer.position_ms = pip.position_ms;
                viewer.playing = pip.playing;
                viewer.volume = pip.volume;
                viewer.muted = pip.muted;
                viewer.looping = pip.looping;
                viewer.zoom = pip.zoom;
                viewer.view_mode = pip.view_mode;
                let mut dialog = Dialog::new("session-media", Body::Media(Box::new(viewer)));
                dialog.size = Size::Large;
                self.open_dialog(dialog);
            }
            "media.pip.move.left"
            | "media.pip.move.right"
            | "media.pip.move.up"
            | "media.pip.move.down" => {
                let Some(viewer) = self.pip_media.as_mut() else {
                    return false;
                };
                let (dx, dy) = match id {
                    "media.pip.move.left" => (-2, 0),
                    "media.pip.move.right" => (2, 0),
                    "media.pip.move.up" => (0, -1),
                    _ => (0, 1),
                };
                viewer.move_pip(dx, dy);
            }
            _ => return false,
        }
        self.dirty = true;
        true
    }

    /// Rows of a transcript image strip, 0 while `session.image_preview` is off.
    pub fn session_image_height(&self) -> u16 {
        if self.config.bool("session.image_preview") == Some(true) {
            images::preview_height(self.size.1)
        } else {
            0
        }
    }

    /// `imageAttachments`: the prompt's inline images, deduplicated like `deduplicatePromptImages`, with their
    /// mentions.
    pub fn prompt_images(&self) -> Vec<(String, Option<String>)> {
        prompt_images(&self.editor.info().files)
    }

    /// Prompt attachments supported by the viewer, with video kinds retained for hidden `media:` URIs.
    pub fn prompt_media(&self) -> Vec<(String, Option<String>, bool)> {
        self.editor
            .info()
            .files
            .iter()
            .filter_map(|file| {
                let uri = file.get("uri")?.as_str()?;
                let mime = file.get("mime").and_then(Value::as_str);
                let name = file.get("name").and_then(Value::as_str);
                let kind = super::media::media_kind(mime, name)?;
                Some((
                    uri.to_string(),
                    file.get("mention")
                        .and_then(|m| m.get("text"))
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    kind == super::media::MediaKind::Video,
                ))
            })
            .collect()
    }

    /// The prompt's preview strip rows (`prompt.image_preview`), `inner` columns wide.
    pub(super) fn prompt_strip(&self, inner: u16) -> Option<Arc<Strip>> {
        if self.config.bool("prompt.image_preview") != Some(true) {
            return None;
        }
        let media = self.prompt_media();
        if media.is_empty() {
            return None;
        }
        let imgs: Vec<(String, Option<String>)> = media
            .iter()
            .map(|(uri, mention, _)| (uri.clone(), mention.clone()))
            .collect();
        let height = images::preview_height(self.size.1);
        let mut s = images::strip(
            imgs.iter().map(|(u, _)| u.clone()).collect(),
            height,
            inner,
            true,
        );
        s.mentions = imgs.into_iter().map(|(_, m)| m).collect();
        s.videos = media.iter().map(|(_, _, video)| *video).collect();
        Some(Arc::new(s))
    }

    /// Draw the strips whose rows are at `rows` (`(row index from area.y, row)`), clipped to `clip`.
    pub(super) fn draw_strip_rows(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        rows: &[(usize, ImageRow)],
        clip: Rect,
    ) {
        let near: Vec<String> = rows
            .iter()
            .flat_map(|(_, r)| {
                r.strip
                    .uris
                    .iter()
                    .zip(r.strip.videos.iter())
                    .filter(|(_, is_video)| **is_video)
                    .map(|(uri, _)| uri.clone())
                    .collect::<Vec<_>>()
            })
            .collect();
        self.stills.keep(&near);
        self.stills.forget_far(&near);
        let mut seen: HashSet<usize> = HashSet::new();
        for (i, r) in rows {
            if !seen.insert(Arc::as_ptr(&r.strip) as usize) {
                continue;
            }
            let top = area.y as i32 + *i as i32 - r.row as i32;
            self.draw_image_strip(buf, area.x, top, &r.strip, clip);
        }
    }

    fn draw_image_strip(&mut self, buf: &mut Buffer, x0: u16, top: i32, strip: &Strip, clip: Rect) {
        let h = strip.height as u32;
        // The prompt's texts are muted; the transcript's have no color of their own.
        let text_fg = if strip.more_opens {
            self.theme().text.muted.tui()
        } else {
            DEFAULT_FG
        };
        for (j, &(bx, bw)) in strip.boxes.iter().enumerate() {
            let Some(uri) = strip.uris.get(j) else {
                continue;
            };
            let bx = x0 + bx;
            if strip.videos.get(j).copied().unwrap_or(false) {
                self.draw_inline_video(buf, uri, bx, top, bw, h, clip, text_fg);
            } else {
                match self.images.get(uri) {
                    Loaded::Ready(p) => {
                        self.gfx
                            .draw_at(buf, &p, bx as i32, top, bw as u32, h, Fit::Cover, clip)
                    }
                    Loaded::Failed => {
                        center_text(buf, "No preview", bx, top, bw, strip.height, text_fg, clip)
                    }
                    Loaded::Pending => {}
                }
            }
            self.image_box_hit(Rect::new(bx, top.max(0) as u16, bw, 0), top, strip, j, clip);
        }
        if let Some((mx, mw, label)) = &strip.more {
            let mx = x0 + mx;
            center_text(buf, label, mx, top, *mw, strip.height, text_fg, clip);
            if strip.more_opens {
                self.image_box_hit(
                    Rect::new(mx, 0, *mw, 0),
                    top,
                    strip,
                    strip.boxes.len(),
                    clip,
                );
            }
        }
    }

    // reason: each parameter is an independent input; a parameter struct would only rename them.
    /// The live-playing tile: frames advance at the configured fps while
    /// hovered, falling back to the still (or placeholder text) per frame.
    #[allow(clippy::too_many_arguments)]
    fn draw_hover_video(
        &mut self,
        buf: &mut Buffer,
        uri: &str,
        x: u16,
        top: i32,
        width: u16,
        height: u32,
        clip: Rect,
        text_fg: Color,
    ) {
        self.inline_video_active = true;
        let still_key = super::media::stills::still_uri(uri);
        if self.inline_video_finished.contains(uri) {
            if let Loaded::Ready(picture) = self.images.get(&still_key) {
                self.gfx.draw_at(
                    buf,
                    &picture,
                    x as i32,
                    top,
                    width as u32,
                    height,
                    Fit::Cover,
                    clip,
                );
            } else {
                center_text(buf, "Video", x, top, width, height as u16, text_fg, clip);
            }
            return;
        }
        let frame = *self.inline_video_frames.entry(uri.to_string()).or_default();
        let interval = super::media::frame_interval().as_millis().max(1) as u64;
        let key = super::media::inline_frame_uri(uri, frame);
        match self.images.get(&key) {
            Loaded::Ready(picture) => {
                self.gfx.draw_at(
                    buf,
                    &picture,
                    x as i32,
                    top,
                    width as u32,
                    height,
                    Fit::Cover,
                    clip,
                );
            }
            _ => {
                if let Loaded::Ready(picture) = self.images.get(&still_key) {
                    self.gfx.draw_at(
                        buf,
                        &picture,
                        x as i32,
                        top,
                        width as u32,
                        height,
                        Fit::Cover,
                        clip,
                    );
                } else if frame > 0 {
                    let previous = super::media::inline_frame_uri(uri, frame - 1);
                    if let Loaded::Ready(picture) = self.images.get(&previous) {
                        self.gfx.draw_at(
                            buf,
                            &picture,
                            x as i32,
                            top,
                            width as u32,
                            height,
                            Fit::Cover,
                            clip,
                        );
                    } else {
                        center_text(buf, "Video", x, top, width, height as u16, text_fg, clip);
                    }
                } else {
                    center_text(buf, "Video", x, top, width, height as u16, text_fg, clip);
                }
            }
        }
        let task_key = uri.to_string();
        let due = self
            .inline_video_last_frame
            .get(uri)
            .is_none_or(|last| last.elapsed().as_millis() as u64 >= interval);
        if due && self.video_requested.insert(task_key.clone()) {
            let (client, cache, source, at, prefer_server, uri_key, frame_index) = (
                self.client.clone(),
                self.media.clone(),
                uri.to_string(),
                frame * interval,
                !self.opts.local_server,
                key.clone(),
                frame,
            );
            let directory = self
                .session()
                .map(|session| session.location.directory.clone());
            let unavailable_source = source.clone();
            self.spawn(
                async move {
                    super::media::decode_video_frame(
                        source,
                        at,
                        directory,
                        prefer_server,
                        client,
                        cache,
                        false,
                    )
                    .await
                },
                move |app, result| {
                    app.images.resolve(
                        &uri_key,
                        result.as_ref().ok().map(|frame| frame.png.as_slice()),
                    );
                    if result.is_ok() {
                        app.inline_video_frames
                            .insert(task_key.clone(), frame_index + 1);
                        app.inline_video_last_frame
                            .insert(task_key.clone(), std::time::Instant::now());
                    } else if frame_index == 0 {
                        if app.video_unavailable.insert(unavailable_source) {
                            app.toast(Toast::new(
                                "warning",
                                "Video preview unavailable (ffmpeg is required)",
                            ));
                        }
                    } else {
                        app.inline_video_finished.insert(task_key.clone());
                    }
                    app.video_requested.remove(&task_key);
                    app.dirty = true;
                },
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_inline_video(
        &mut self,
        buf: &mut Buffer,
        uri: &str,
        x: u16,
        top: i32,
        width: u16,
        height: u32,
        clip: Rect,
        text_fg: Color,
    ) {
        if self.video_unavailable.contains(uri) {
            center_text(
                buf,
                "Video unavailable",
                x,
                top,
                width,
                height as u16,
                text_fg,
                clip,
            );
            return;
        }
        // The hovered tile plays live (upstream: only the active tile gets a
        // player); every other video tile shows its still.
        if self.hover_video.as_deref() == Some(uri) {
            self.draw_hover_video(buf, uri, x, top, width, height, clip, text_fg);
            return;
        }
        // A still: one decoded poster frame, shown while nobody plays the
        // tile (upstream `stills.rs`). Decodes run one at a time, gated on
        // scroll rest / the tile staying near the screen.
        let key = super::media::stills::still_uri(uri);
        match self.images.get(&key) {
            Loaded::Ready(picture) => {
                self.gfx.draw_at(
                    buf,
                    &picture,
                    x as i32,
                    top,
                    width as u32,
                    height,
                    Fit::Cover,
                    clip,
                );
                if let Some(duration_ms) = self.stills.get(uri).and_then(|still| still.duration_ms)
                {
                    let text = format!(
                        "▶ {}",
                        super::media::format_duration(duration_ms as f64 / 1000.0)
                    );
                    let y = top + height as i32 - 1;
                    if y >= clip.y as i32 && y < clip.bottom() as i32 && y >= 0 {
                        buf.set_string(x + 1, y as u16, text, Style::default().fg(Color::White));
                    }
                }
                return;
            }
            Loaded::Failed => {
                center_text(buf, "Video", x, top, width, height as u16, text_fg, clip);
                return;
            }
            Loaded::Pending => {}
        }
        center_text(buf, "Video", x, top, width, height as u16, text_fg, clip);
        if self.stills.reading() || !self.stills.due(uri) {
            return;
        }
        self.stills.set_reading(true);
        self.images.get(&key);
        let (client, cache, source, prefer_server) = (
            self.client.clone(),
            self.media.clone(),
            uri.to_string(),
            !self.opts.local_server,
        );
        let directory = self
            .session()
            .map(|session| session.location.directory.clone());
        let unavailable_source = source.clone();
        let still_key = key.clone();
        let still_source = uri.to_string();
        self.spawn(
            async move {
                // Probe explains the poster time; a long video decodes twice
                // (probe frame discarded) so the still lands at poster_time.
                let first = super::media::decode_video_frame(
                    source.clone(),
                    0,
                    directory.clone(),
                    prefer_server,
                    client.clone(),
                    cache.clone(),
                    true,
                )
                .await?;
                let duration_ms = first.duration_ms;
                let poster_ms = duration_ms
                    .map(|d| (super::media::poster_time(d as f64 / 1000.0) * 1000.0) as u64)
                    .unwrap_or(0);
                if poster_ms > 0 {
                    super::media::decode_video_frame(
                        source,
                        poster_ms,
                        directory,
                        prefer_server,
                        client,
                        cache,
                        false,
                    )
                    .await
                    .map(|frame| (frame, duration_ms))
                } else {
                    Ok((first, duration_ms))
                }
            },
            move |app, result| {
                app.stills.set_reading(false);
                match result {
                    Ok((frame, duration_ms)) => {
                        app.images.resolve(&still_key, Some(frame.png.as_slice()));
                        app.stills.insert(
                            still_source.clone(),
                            super::media::stills::Still {
                                frame_key: still_key.clone(),
                                duration_ms,
                                used: 0,
                            },
                        );
                    }
                    Err(_) => {
                        app.images.resolve(&still_key, None);
                        if app.video_unavailable.insert(unavailable_source) {
                            app.toast(Toast::new(
                                "warning",
                                "Video preview unavailable (ffmpeg is required)",
                            ));
                        }
                    }
                }
                app.dirty = true;
            },
        );
    }

    /// A click on the box opens the preview at `index`; it wins over the row's own click.
    fn image_box_hit(&mut self, r: Rect, top: i32, strip: &Strip, index: usize, clip: Rect) {
        let y0 = top.max(clip.y as i32);
        let y1 = (top + strip.height as i32).min(clip.bottom() as i32);
        if y1 <= y0 {
            return;
        }
        let rect = Rect::new(r.x, y0 as u16, r.width, (y1 - y0) as u16).intersection(clip);
        if rect.is_empty() {
            return;
        }
        self.hits.insert(
            0,
            (
                rect,
                Click::Custom(format!("{}{}", images::CLICK, self.image_hits.len())),
            ),
        );
        self.image_hits.push((
            strip.uris.clone(),
            strip.mentions.clone(),
            index,
            strip.videos.get(index).copied().unwrap_or(false),
        ));
    }

    /// `dialog.replace(() => <DialogImagePreview images initial />)`.
    pub fn open_image_preview(
        &mut self,
        uris: Vec<String>,
        mentions: Vec<Option<String>>,
        initial: usize,
    ) {
        if uris.is_empty() {
            return;
        }
        let mut d = Dialog::new(
            PREVIEW_PURPOSE,
            Body::Image(Box::new(ImagePreview::new(uris, mentions, initial))),
        );
        d.size = Size::XLarge;
        d.centered = true;
        self.open_dialog(d);
    }

    /// The messages the media gallery shows: the visible transcript —
    /// queued pending prompts and anything at/after the revert boundary
    /// (by position) are hidden, as in the transcript itself.
    pub(super) fn gallery_messages(&self, sid: &str) -> Vec<crate::api::types::Message> {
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
    pub(super) fn image_click(&mut self, n: &str) {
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
            let items = super::media::collect_media_with_reply(
                &visible,
                directory.as_deref(),
                home.as_deref(),
                &|file| self.reply_found(file),
                self.opts.local_server,
            );
            if let Some(clicked) = items
                .iter()
                .position(|item| item.uri == *uri && item.kind == super::media::MediaKind::Video)
                .map(|position| items[position].clone())
            {
                self.open_gallery(&sid, Some(clicked));
                return;
            }
        }
        if let Some(uri) = uris.get(index)
            && uri.to_ascii_lowercase().starts_with("data:video/")
        {
            let item = super::media::MediaItem {
                id: format!("inline:{index}"),
                kind: super::media::MediaKind::Video,
                mime: String::new(),
                uri: uri.clone(),
                name: None,
                directory: None,
            };
            let mut dialog = Dialog::new(
                "session-media",
                Body::Media(Box::new(super::media::MediaViewer::new(vec![item], 0))),
            );
            dialog.size = Size::Large;
            self.open_dialog(dialog);
            return;
        }
        self.open_image_preview(uris, mentions, index);
    }

    /// `prompt.images.view`: the preview of the prompt's images, from the first.
    pub(super) fn view_prompt_images(&mut self) -> bool {
        let media = self.prompt_media();
        if media.is_empty() {
            return false;
        }
        if media.iter().any(|(_, _, video)| *video) {
            let items = media
                .into_iter()
                .enumerate()
                .map(|(index, (uri, _, video))| super::media::MediaItem {
                    id: format!("prompt:{index}"),
                    kind: if video {
                        super::media::MediaKind::Video
                    } else {
                        super::media::MediaKind::Image
                    },
                    mime: String::new(),
                    uri,
                    name: None,
                    directory: None,
                })
                .collect();
            let mut dialog = Dialog::new(
                "prompt-media",
                Body::Media(Box::new(super::media::MediaViewer::new(items, 0))),
            );
            dialog.size = Size::Large;
            self.open_dialog(dialog);
        } else {
            let (uris, mentions) = media
                .into_iter()
                .map(|(uri, mention, _)| (uri, mention))
                .unzip();
            self.open_image_preview(uris, mentions, 0);
        }
        true
    }

    /// Open the session media gallery, including video attachments and tool-produced files.
    /// Home directory for `~/` reply mentions: only when the server runs on this machine
    /// (upstream `mentioned()`), else `None` and `~/` paths never resolve.
    pub(super) fn reply_home(&self) -> Option<String> {
        if self.opts.local_server {
            dirs::home_dir()
                .map(|p| p.display().to_string())
                .filter(|s| !s.is_empty())
        } else {
            None
        }
    }

    pub(super) fn reply_found(&self, file: &str) -> bool {
        self.reply_checks.get(file) == Some(&true)
    }

    /// Starts existence checks for the videos finished replies in this session name
    /// (upstream media `checks::exists`): a found file later renders as an inline tile
    /// and joins the session gallery. Each check runs once; completion bumps
    /// `reply_epoch` so cached transcript rows re-render with the new tile.
    pub(super) fn ensure_reply_checks(&mut self, sid: &str) {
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
                for (file, _) in super::media::mentioned_videos(text, &directory, home.as_deref()) {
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
                let items: Vec<super::media::MediaItem> = self
                    .store
                    .messages(sid)
                    .iter()
                    .flat_map(|m| {
                        super::media::reply_media(m, &directory, home.as_deref(), &|file| {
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

    /// The open media viewer's mutable state (dialog only; PiP scrubbing is not supported).
    pub(super) fn media_viewer_mut(&mut self) -> Option<&mut super::media::MediaViewer> {
        match self.dialogs.last_mut().map(|d| &mut d.body) {
            Some(crate::ui::dialog::Body::Media(v)) => Some(v),
            _ => None,
        }
    }

    fn seek_apply(&mut self, time_ms: u64) {
        if let Some(viewer) = self.media_viewer_mut() {
            viewer.seek_to(time_ms);
        }
        self.dirty = true;
    }

    fn schedule_seek_timer(&mut self) {
        if self.seek_timer_scheduled {
            return;
        }
        let Some(due) = self
            .media_viewer_mut()
            .and_then(|viewer| viewer.seek_throttle.due())
        else {
            return;
        };
        self.seek_timer_scheduled = true;
        let wait = due.saturating_duration_since(std::time::Instant::now());
        self.spawn(
            async move {
                tokio::time::sleep(wait).await;
                anyhow::Ok(())
            },
            |app, _| {
                app.seek_timer_scheduled = false;
                app.seek_throttle_due();
            },
        );
    }

    /// Pushes a scrub seek through the viewer's throttle (upstream `Transport::seek`).
    pub(super) fn seek_push(&mut self, time_ms: u64) {
        let applied = self.media_viewer_mut().and_then(|viewer| {
            viewer
                .seek_throttle
                .push(time_ms, std::time::Instant::now())
        });
        if let Some(time) = applied {
            self.seek_apply(time);
        }
        self.schedule_seek_timer();
    }

    /// Lands a scrub seek at once (upstream `Transport::land`).
    pub(super) fn seek_land(&mut self, time_ms: u64) {
        let applied = self.media_viewer_mut().and_then(|viewer| {
            viewer
                .seek_throttle
                .flush(time_ms, std::time::Instant::now())
        });
        if let Some(time) = applied {
            self.seek_apply(time);
        }
    }

    /// Mouse handling for the viewer seek bar (upstream `SeekBar::mouse`): press pauses
    /// and scrubs, drag seeks through the throttle, release lands and resumes.
    /// Returns true when the event was consumed by the seek bar.
    pub(super) fn seek_mouse(&mut self, m: crossterm::event::MouseEvent) -> bool {
        use crossterm::event::{MouseButton, MouseEventKind};
        let Some(rect) = self.seek_bar_rect else {
            return false;
        };
        let qualifies = matches!(
            self.media_viewer_mut(),
            Some(v) if v.current_is_video() && v.duration_ms.is_some_and(|d| d > 0)
        );
        if !qualifies {
            return false;
        }
        let in_row = m.row == rect.y;
        let in_bar = in_row && m.column >= rect.x && m.column < rect.right();
        let scrubbing = self
            .media_viewer_mut()
            .is_some_and(|viewer| viewer.seek_scrubbing);
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) if in_bar => {
                let was_playing = match self.dialogs.last().map(|d| &d.body) {
                    Some(crate::ui::dialog::Body::Media(viewer)) => Some(viewer.playing),
                    _ => None,
                };
                let Some(was_playing) = was_playing else {
                    return false;
                };
                self.seek_resume_playing = was_playing;
                if let Some(viewer) = self.media_viewer_mut() {
                    viewer.playing = false;
                    viewer.seek_scrubbing = true;
                }
                self.seek_scrub_to(m.column);
                true
            }
            MouseEventKind::Drag(MouseButton::Left) if scrubbing => {
                self.seek_scrub_to(m.column);
                true
            }
            MouseEventKind::Up(MouseButton::Left) if scrubbing => {
                let time_ms = self.seek_time_at_column(m.column);
                if let Some(time_ms) = time_ms {
                    self.seek_land(time_ms);
                }
                let resume = self.seek_resume_playing;
                if let Some(viewer) = self.media_viewer_mut() {
                    viewer.seek_scrubbing = false;
                    viewer.playing = resume;
                }
                self.dirty = true;
                true
            }
            MouseEventKind::Moved if in_bar => {
                if let Some(viewer) = self.media_viewer_mut() {
                    viewer.seek_hover = Some(m.column.saturating_sub(rect.x));
                }
                self.dirty = true;
                true
            }
            MouseEventKind::Moved if !scrubbing => {
                let had_hover = self
                    .media_viewer_mut()
                    .is_some_and(|viewer| viewer.seek_hover.take().is_some());
                if had_hover {
                    self.dirty = true;
                }
                had_hover
            }
            _ => false,
        }
    }

    fn seek_time_at_column(&self, column: u16) -> Option<u64> {
        let rect = self.seek_bar_rect?;
        let duration = match self.dialogs.last().map(|d| &d.body) {
            Some(crate::ui::dialog::Body::Media(viewer)) => viewer.duration_ms?,
            _ => return None,
        };
        let col = column
            .saturating_sub(rect.x)
            .min(rect.width.saturating_sub(1));
        let seconds = super::media::seek_time_at(col, rect.width, duration as f64 / 1000.0);
        Some((seconds * 1000.0).round() as u64)
    }

    fn seek_scrub_to(&mut self, column: u16) {
        let rect = self.seek_bar_rect;
        if let Some(viewer) = self.media_viewer_mut()
            && let Some(rect) = rect
        {
            viewer.seek_hover = Some(column.saturating_sub(rect.x));
        }
        if let Some(time_ms) = self.seek_time_at_column(column) {
            self.seek_push(time_ms);
        }
    }

    fn seek_throttle_due(&mut self) {
        let applied = self
            .media_viewer_mut()
            .and_then(|viewer| viewer.seek_throttle.take_due(std::time::Instant::now()));
        if let Some(time) = applied {
            self.seek_apply(time);
        }
        self.schedule_seek_timer();
    }

    pub(super) fn view_session_media(&mut self) -> bool {
        let Some(sid) = self.session_id().map(|s| s.to_string()) else {
            return false;
        };
        self.open_gallery(&sid, None);
        true
    }

    /// Before the dialog is drawn: whether its image failed (the footer says "No preview").
    pub(super) fn prepare_image_dialog(&mut self) {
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
    pub(super) fn draw_image_dialog(&mut self, buf: &mut Buffer, rect: Rect, area: Rect) {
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
    pub(super) fn fetch_wanted_images(&mut self) {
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

/// `<text>` centered in a `width` x `height` box at `(x, top)` (`alignItems`/`justifyContent: center`), truncated.
#[allow(clippy::too_many_arguments)]
fn center_text(
    buf: &mut Buffer,
    text: &str,
    x: u16,
    top: i32,
    width: u16,
    height: u16,
    fg: Color,
    clip: Rect,
) {
    let text = locale::take_width(text, width as usize);
    let tw = sw(&text) as u16;
    let tx = x + (width - tw).div_ceil(2);
    let ty = top + height as i32 / 2;
    if ty < clip.y as i32 || ty >= clip.bottom() as i32 || ty < 0 {
        return;
    }
    let max = clip.right().saturating_sub(tx) as usize;
    if tx >= clip.x {
        put(buf, tx, ty as u16, &text, Style::default().fg(fg), max);
    }
}

/// `deduplicatePromptImages(files).filter(uri starts with data:image/)` with each file's mention text.
pub fn prompt_images(files: &[Value]) -> Vec<(String, Option<String>)> {
    let mut seen: std::collections::HashMap<String, HashSet<String>> =
        std::collections::HashMap::new();
    let dedupe = files.len() >= 2;
    files
        .iter()
        .filter(|f| {
            let uri = f.get("uri").and_then(|u| u.as_str()).unwrap_or("");
            let mention = f
                .get("mention")
                .and_then(|m| m.get("text"))
                .and_then(|t| t.as_str())
                .unwrap_or("");
            if !dedupe || !uri.starts_with("data:image/") || mention.is_empty() {
                return true;
            }
            let meta = serde_json::to_string(&(f.get("name"), f.get("description"), mention))
                .unwrap_or_default();
            seen.entry(meta).or_default().insert(uri.to_string())
        })
        .filter_map(|f| {
            let uri = f.get("uri").and_then(|u| u.as_str())?;
            uri.starts_with("data:image/").then(|| {
                (
                    uri.to_string(),
                    f.get("mention")
                        .and_then(|m| m.get("text"))
                        .and_then(|t| t.as_str())
                        .map(|s| s.to_string()),
                )
            })
        })
        .collect()
}

/// Draw a frame with images: render, finish the images (their escapes go out before the cell diff), then apply
/// the cell diff and the cursor. `write` receives the escapes.
pub fn draw_frame<B: ratatui::backend::Backend>(
    term: &mut ratatui::Terminal<B>,
    app: &mut App,
    write: &mut dyn FnMut(&str),
) -> Result<(), B::Error> {
    term.autoresize()?;
    let mut frame = term.get_frame();
    app.draw(&mut frame);
    let bytes = app.gfx.finish(frame.buffer_mut());
    if !bytes.is_empty() {
        write(&bytes);
    }
    let cursor = app.frame_cursor.map(ratatui::layout::Position::from);
    term.apply_buffer_with_cursor(cursor)?;
    Ok(())
}
