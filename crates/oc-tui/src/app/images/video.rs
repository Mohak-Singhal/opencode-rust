use super::*;

impl App {
    /// The live-playing tile: frames advance at the configured fps while
    /// hovered, falling back to the still (or placeholder text) per frame.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::app) fn draw_hover_video(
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
        let still_key = super::super::media::stills::still_uri(uri);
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
        let interval = super::super::media::frame_interval().as_millis().max(1) as u64;
        let key = super::super::media::inline_frame_uri(uri, frame);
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
                    let previous = super::super::media::inline_frame_uri(uri, frame - 1);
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
                    super::super::media::decode_video_frame(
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
    pub(in crate::app) fn draw_inline_video(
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
        let key = super::super::media::stills::still_uri(uri);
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
                        super::super::media::format_duration(duration_ms as f64 / 1000.0)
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
                let first = super::super::media::decode_video_frame(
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
                    .map(|d| (super::super::media::poster_time(d as f64 / 1000.0) * 1000.0) as u64)
                    .unwrap_or(0);
                if poster_ms > 0 {
                    super::super::media::decode_video_frame(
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
                            super::super::media::stills::Still {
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
}
