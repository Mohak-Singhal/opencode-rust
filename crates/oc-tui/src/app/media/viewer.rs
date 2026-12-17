use super::*;

impl App {
    pub(in crate::app) fn reconcile_media_audio(&mut self) {
        let viewer = self
            .dialogs
            .last()
            .and_then(|dialog| match &dialog.body {
                crate::ui::dialog::Body::Media(viewer) => Some(viewer.as_ref()),
                _ => None,
            })
            .or(self.pip_media.as_ref());
        let desired = viewer.and_then(|viewer| {
            let item = viewer.items.get(viewer.index)?;
            (item.kind == MediaKind::Video && viewer.playing).then(|| AudioDesired {
                uri: item.uri.clone(),
                directory: item.directory.clone(),
                prefer_server: !self.opts.local_server,
                position_ms: viewer.position_ms,
                volume: viewer.volume,
                muted: viewer.muted,
                looping: viewer.looping,
            })
        });
        self.media_audio
            .reconcile(desired, self.client.clone(), self.media.clone());
        if self.media_audio.take_error() {
            self.toast(Toast::new(
                "warning",
                "Audio playback unavailable (ffplay or media source unavailable)",
            ));
        }
    }

    /// Queue a fresh viewer frame when the current item is a video. The extracted PNG is decoded by the
    /// regular graphics store and rendered by Kitty/Sixel/Unicode exactly like an image attachment.
    pub fn prepare_media_frame(&mut self) {
        let viewer = match self.dialogs.last_mut().and_then(|d| match &mut d.body {
            crate::ui::dialog::Body::Media(v) => Some(v),
            _ => None,
        }) {
            Some(v) => v,
            None => match self.pip_media.as_mut() {
                Some(v) => v,
                None => return,
            },
        };
        let Some(item) = viewer.items.get(viewer.index) else {
            return;
        };
        if item.kind == MediaKind::Image {
            let uri = item.uri.clone();
            let _ = self.images.get(&uri);
            return;
        }
        if self.video_unavailable.contains(&item.uri) {
            return;
        }
        if item.kind != MediaKind::Video || viewer.frame_loading || viewer.frame_uri.is_some() {
            return;
        }
        let key = format!("video-frame:{}:{}", item.id, viewer.position_ms);
        viewer.frame_uri = Some(key.clone());
        viewer.frame_loading = true;
        let (uri, at, directory, prefer_server, client, cache, probe) = (
            item.uri.clone(),
            viewer.position_ms,
            item.directory.clone(),
            !self.opts.local_server,
            self.client.clone(),
            self.media.clone(),
            viewer.duration_ms.is_none(),
        );
        let unavailable_source = uri.clone();
        self.spawn(
            async move {
                decode_video_frame(uri, at, directory, prefer_server, client, cache, probe).await
            },
            move |app, result| {
                app.images
                    .resolve(&key, result.as_ref().ok().map(|frame| frame.png.as_slice()));
                let duration_ms = result.as_ref().ok().and_then(|frame| frame.duration_ms);
                if result.is_err() && app.video_unavailable.insert(unavailable_source) {
                    app.toast(Toast::new(
                        "warning",
                        "Video playback unavailable (ffmpeg is required)",
                    ));
                }
                if let Some(crate::ui::dialog::Body::Media(viewer)) =
                    app.dialogs.last_mut().map(|d| &mut d.body)
                    && viewer.frame_loading
                    && viewer
                        .frame_uri
                        .as_deref()
                        .is_none_or(|current| current == key)
                {
                    viewer.frame_loading = false;
                    viewer.duration_ms = duration_ms.or(viewer.duration_ms);
                }
                if let Some(viewer) = app.pip_media.as_mut()
                    && viewer.frame_loading
                    && viewer
                        .frame_uri
                        .as_deref()
                        .is_none_or(|current| current == key)
                {
                    viewer.frame_loading = false;
                    viewer.duration_ms = duration_ms.or(viewer.duration_ms);
                }
                app.dirty = true;
            },
        );
    }

    /// Draw the current viewer/PiP video frame within a bounded terminal viewport.
    pub fn draw_media_frame(
        &mut self,
        buf: &mut ratatui::buffer::Buffer,
        area: ratatui::layout::Rect,
        pip: bool,
    ) {
        let viewer = if pip {
            self.pip_media.as_ref()
        } else {
            self.dialogs.last().and_then(|d| match &d.body {
                crate::ui::dialog::Body::Media(v) => Some(v.as_ref()),
                _ => None,
            })
        };
        let Some(viewer) = viewer else { return };
        let rect = if pip {
            // Upstream PiP geometry (cli-rs media/pip.rs `size`/`place`): a third of the
            // width within 24..48 cells, video rows from the aspect, +2 chrome rows.
            let aspect = viewer
                .items
                .get(viewer.index)
                .and_then(|item| match item.kind {
                    MediaKind::Video => self.images.ready(&item.uri).or_else(|| {
                        viewer
                            .frame_uri
                            .as_deref()
                            .and_then(|k| self.images.ready(k))
                    }),
                    MediaKind::Image | MediaKind::Other => None,
                })
                .filter(|frame| frame.height > 0)
                .map_or(16.0 / 9.0, |frame| frame.width as f64 / frame.height as f64);
            let (px, py) = self.gfx.cell_pixels();
            let cell_aspect = if px > 0 { py as f64 / px as f64 } else { 2.0 };
            let (w, rows) = pip_size((area.width, area.height), aspect, cell_aspect);
            let default = pip_place((area.width, area.height), (w, rows), None);
            let moved = (viewer.pip_x != 0 || viewer.pip_y != 0).then_some((
                default.0 as i32 + i32::from(viewer.pip_x),
                default.1 as i32 + i32::from(viewer.pip_y),
            ));
            let (left, top) = pip_place((area.width, area.height), (w, rows), moved);
            ratatui::layout::Rect::new(
                area.x + left,
                area.y + top,
                w,
                rows.saturating_add(2).min(area.height),
            )
        } else {
            ratatui::layout::Rect::new(
                area.x + 4,
                area.y + 5,
                area.width.saturating_sub(8),
                area.height.saturating_sub(12),
            )
        };
        if pip && !rect.is_empty() {
            self.pip_rect = Some(rect);
        }
        let item = viewer.items.get(viewer.index);
        let key = item.and_then(|item| match item.kind {
            MediaKind::Image => Some(item.uri.as_str()),
            MediaKind::Video => viewer.frame_uri.as_deref(),
            MediaKind::Other => None,
        });
        let Some(frame) = key.and_then(|k| self.images.ready(k)) else {
            if let Some(item) = item.filter(|item| item.kind == MediaKind::Video) {
                let label = if self.video_unavailable.contains(&item.uri) {
                    "Video unavailable (ffmpeg required)"
                } else if viewer.frame_loading {
                    "Decoding video frame…"
                } else {
                    "Video frame unavailable"
                };
                let x = area.x + area.width.saturating_sub(label.len() as u16) / 2;
                let y = area.y + area.height / 2;
                buf.set_string(
                    x,
                    y,
                    label,
                    ratatui::style::Style::default().fg(ratatui::style::Color::White),
                );
            }
            return;
        };
        if !rect.is_empty() {
            let zoom = viewer.zoom.max(1) as u32;
            let crop_w = (frame.width / zoom).max(1);
            let crop_h = (frame.height / zoom).max(1);
            let sx = ((frame.width - crop_w) / 2)
                .saturating_add_signed(viewer.pan_x as i32)
                .min(frame.width - crop_w);
            let sy = ((frame.height - crop_h) / 2)
                .saturating_add_signed(viewer.pan_y as i32)
                .min(frame.height - crop_h);
            let crop = frame.extract(sx, sy, crop_w, crop_h);
            let fit = match viewer.view_mode {
                MediaViewMode::Fit => crate::graphics::Fit::Fit,
                MediaViewMode::Fill => crate::graphics::Fit::Cover,
                MediaViewMode::Actual => crate::graphics::Fit::Fit,
            };
            // PiP: title row on top, video stage below it, transport row at the bottom.
            let stage_rect = if pip {
                ratatui::layout::Rect::new(
                    rect.x,
                    rect.y + 1,
                    rect.width,
                    rect.height.saturating_sub(2),
                )
            } else {
                rect
            };
            if viewer.view_mode == MediaViewMode::Actual {
                let (px, py) = self.gfx.cell_pixels();
                let natural_w = (crop.width.div_ceil(px))
                    .min(stage_rect.width as u32)
                    .max(1) as u16;
                let natural_h = (crop.height.div_ceil(py))
                    .min(stage_rect.height as u32)
                    .max(1) as u16;
                let stage = ratatui::layout::Rect::new(
                    stage_rect.x + stage_rect.width.saturating_sub(natural_w) / 2,
                    stage_rect.y + stage_rect.height.saturating_sub(natural_h) / 2,
                    natural_w,
                    natural_h,
                );
                self.gfx.draw(buf, &Arc::new(crop), stage, fit, rect);
            } else {
                self.gfx.draw(buf, &Arc::new(crop), stage_rect, fit, rect);
            }
        }
        if pip && !rect.is_empty() {
            // Title row (upstream PiP): grip, name, expand ⤢, close ✕ — controls record
            // their cells for mouse clicks and never start a drag.
            let (base_fg, muted_fg, name) = {
                let t = self.theme();
                (
                    t.text.base,
                    t.text.muted,
                    viewer
                        .items
                        .get(viewer.index)
                        .and_then(|item| item.name.as_deref())
                        .unwrap_or("Unnamed media")
                        .to_string(),
                )
            };
            let close_x = rect.right().saturating_sub(2);
            let expand_x = close_x.saturating_sub(2);
            self.pip_expand_rect = Some(ratatui::layout::Rect::new(expand_x, rect.y, 1, 1));
            self.pip_close_rect = Some(ratatui::layout::Rect::new(close_x, rect.y, 1, 1));
            let title_style = ratatui::style::Style::default().fg(base_fg.tui());
            buf.set_string(
                rect.x + 1,
                rect.y,
                "⠿",
                ratatui::style::Style::default().fg(muted_fg.tui()),
            );
            let name_avail = expand_x.saturating_sub(rect.x + 3) as usize;
            if name_avail > 0 {
                let shown: String = name.chars().take(name_avail).collect();
                buf.set_string(rect.x + 3, rect.y, shown, title_style);
            }
            buf.set_string(expand_x, rect.y, "⤢", title_style);
            buf.set_string(close_x, rect.y, "✕", title_style);

            let label = if viewer.playing { "▶" } else { "Ⅱ" };
            let text =
                format!("{label} · /media.pip.toggle · /media.pip.expand · /media.pip.close");
            let x = rect.right().saturating_sub(text.chars().count() as u16);
            let y = rect.bottom().saturating_sub(1);
            buf.set_string(
                x,
                y,
                text,
                ratatui::style::Style::default().fg(ratatui::style::Color::White),
            );
        }
    }
}
