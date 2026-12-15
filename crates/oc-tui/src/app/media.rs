//! Stored media references (`experimental.media_blob`, #60116): `util/media.ts` (`createMediaCache`,
//! `isMissingMedia`), `prompt/codec.ts` (`restoredPromptInput`) and `prompt/restore.ts` (`usePromptRestore`).
//!
//! The transcript store reads messages and the inbox with `X-OpenCode-Capabilities: experimental-media-uri`, so a
//! server that keeps media in blobs sends `media:<hash>` refs instead of inline bytes. A ref's bytes are read once
//! (`GET /api/experimental/media/<hash>`) and cached by hash; restoring a sent prompt reads them back into `data:`
//! URIs first.

use std::sync::Arc;

use super::{App, Toast};
use crate::api::Client;
use crate::api::types::{Content, Message};

/// Kind of media exposed by a session message or prompt attachment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Video,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MediaViewMode {
    #[default]
    Fit,
    Fill,
    Actual,
}

/// A stable, user-facing image or video attachment collected from TUI data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaItem {
    pub id: String,
    pub kind: MediaKind,
    pub mime: String,
    pub uri: String,
    pub name: Option<String>,
    /// Server location used when a remote TUI must read a file-backed source.
    pub directory: Option<String>,
}

/// Media classification follows the v2.4.6 viewer's supported image and video extensions.
pub fn media_kind(mime: Option<&str>, name: Option<&str>) -> Option<MediaKind> {
    let mime = mime.unwrap_or_default().to_ascii_lowercase();
    if mime.starts_with("image/") {
        return Some(MediaKind::Image);
    }
    if mime.starts_with("video/") {
        return Some(MediaKind::Video);
    }
    let ext = name?.rsplit_once('.')?.1.to_ascii_lowercase();
    match ext.as_str() {
        "gif" | "jpeg" | "jpg" | "png" | "webp" => Some(MediaKind::Image),
        "mp4" | "mov" | "m4v" => Some(MediaKind::Video),
        _ => None,
    }
}

/// Collect playable media from the current prompt and the session's messages.
/// Tool outputs are included alongside user attachments, matching the upstream gallery model.
pub fn collect_media(messages: &[Message]) -> Vec<MediaItem> {
    collect_media_at(messages, None)
}

pub fn collect_media_at(messages: &[Message], directory: Option<&str>) -> Vec<MediaItem> {
    let mut items = Vec::new();
    for message in messages {
        if let Some(files) = &message.files {
            for (index, file) in files.iter().enumerate() {
                let uri = file.source_uri().or_else(|| {
                    file.data.as_ref().map(|data| {
                        format!(
                            "data:{};base64,{data}",
                            file.mime.as_deref().unwrap_or("application/octet-stream")
                        )
                    })
                });
                let Some(uri) = uri else { continue };
                let Some(kind) = media_kind(file.mime.as_deref(), file.name.as_deref()) else {
                    continue;
                };
                items.push(MediaItem {
                    id: format!("{}:file:{index}", message.id),
                    kind,
                    mime: file.mime.clone().unwrap_or_default(),
                    uri,
                    name: file.name.clone(),
                    directory: directory.map(str::to_string),
                });
            }
        }
        for content in &message.content {
            let Content::Tool(tool) = content else {
                continue;
            };
            for (index, output) in tool
                .state
                .content
                .as_deref()
                .unwrap_or_default()
                .iter()
                .enumerate()
            {
                let Some(uri) = output
                    .uri
                    .as_ref()
                    .filter(|u| u.starts_with("data:") || u.starts_with("media:"))
                else {
                    continue;
                };
                let Some(kind) = media_kind(output.mime.as_deref(), output.name.as_deref()) else {
                    continue;
                };
                items.push(MediaItem {
                    id: format!("{}:tool:{}:{index}", message.id, tool.id),
                    kind,
                    mime: output.mime.clone().unwrap_or_default(),
                    uri: uri.clone(),
                    name: output.name.clone(),
                    directory: directory.map(str::to_string),
                });
            }
        }
    }
    items
}

mod audio;
mod cache;

use audio::AudioDesired;
#[cfg(test)]
use audio::play_audio;
pub use audio::{MediaAudio, MediaViewer};
use cache::frame_interval_at;
pub use cache::{MediaCache, MediaCell, is_missing_media, media_hash};

impl App {
    pub(super) fn reconcile_media_audio(&mut self) {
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
                    MediaKind::Image => None,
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
            // PiP: the video stage is the rect minus its two chrome rows.
            let stage_rect = if pip {
                ratatui::layout::Rect::new(
                    rect.x,
                    rect.y,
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

/// Extract one PNG frame through the terminal graphics image path used for normal attachments.
pub(super) struct DecodedVideoFrame {
    pub png: Vec<u8>,
    pub duration_ms: Option<u64>,
}

pub(super) async fn decode_video_frame(
    uri: String,
    position_ms: u64,
    directory: Option<String>,
    prefer_server: bool,
    client: Client,
    media: Arc<MediaCache>,
    probe: bool,
) -> anyhow::Result<DecodedVideoFrame> {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    use tokio::process::Command;
    let source = if media_hash(&uri).is_some() {
        Some(media.read(&client, &uri).await?.as_ref().clone())
    } else {
        None
    };
    let (input, bytes) = match crate::graphics::decode::source_of(&uri) {
        crate::graphics::decode::Source::File(path) => {
            if path.exists() && !prefer_server {
                (path.to_string_lossy().to_string(), source)
            } else {
                let bytes = client
                    .fs_read(&path.to_string_lossy(), directory.as_deref())
                    .await?;
                ("pipe:0".to_string(), Some(bytes))
            }
        }
        crate::graphics::decode::Source::Bytes(bytes) => ("pipe:0".to_string(), Some(bytes)),
        crate::graphics::decode::Source::Media(_) => ("pipe:0".to_string(), source),
        crate::graphics::decode::Source::Remote(url) => {
            let response = reqwest::get(url).await?.error_for_status()?;
            ("pipe:0".to_string(), Some(response.bytes().await?.to_vec()))
        }
        crate::graphics::decode::Source::Invalid => anyhow::bail!("Unsupported video source"),
    };
    let duration_ms = if probe {
        probe_video_duration(&input, bytes.as_deref()).await
    } else {
        None
    };
    let mut command = Command::new("ffmpeg");
    command
        .args(["-hide_banner", "-loglevel", "error", "-ss"])
        .arg(format!("{:.3}", position_ms as f64 / 1000.0))
        .args([
            "-i",
            &input,
            "-frames:v",
            "1",
            "-f",
            "image2pipe",
            "-vcodec",
            "png",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if input == "pipe:0" {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    let mut child = command.spawn()?;
    if let Some(bytes) = bytes
        && let Some(mut stdin) = child.stdin.take()
    {
        stdin.write_all(&bytes).await?;
    }
    let output = tokio::time::timeout(std::time::Duration::from_secs(3), child.wait_with_output())
        .await
        .map_err(|_| anyhow::anyhow!("ffmpeg frame extraction timed out"))??;
    if !output.status.success() || output.stdout.is_empty() {
        anyhow::bail!("ffmpeg could not decode a frame");
    }
    Ok(DecodedVideoFrame {
        png: output.stdout,
        duration_ms,
    })
}

async fn probe_video_duration(input: &str, bytes: Option<&[u8]>) -> Option<u64> {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    use tokio::process::Command;
    let mut command = Command::new("ffprobe");
    command
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
            input,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if input == "pipe:0" {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    let mut child = command.spawn().ok()?;
    if let (Some(bytes), Some(mut stdin)) = (bytes, child.stdin.take())
        && stdin.write_all(bytes).await.is_err()
    {
        return None;
    }
    let output = tokio::time::timeout(std::time::Duration::from_secs(2), child.wait_with_output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let seconds = std::str::from_utf8(&output.stdout)
        .ok()?
        .trim()
        .parse::<f64>()
        .ok()?;
    (seconds.is_finite() && seconds >= 0.0).then_some((seconds * 1000.0).round() as u64)
}

/// The PiP's width and video rows for a screen and a video's aspect: a third of the width
/// within 24 to 48 cells (upstream cli-rs `media::pip::size`, mirrored verbatim).
pub(super) fn pip_size(screen: (u16, u16), aspect: f64, cell_aspect: f64) -> (u16, u16) {
    let width = screen
        .0
        .min(24)
        .max(((f64::from(screen.0) / 3.0).round() as u16).min(48));
    let rows = (f64::from(width) / (aspect * cell_aspect))
        .round()
        .min(f64::from(screen.1 / 2))
        .max(2.0);
    (width, rows as u16)
}

/// The PiP's place: until dragged, at the right above the prompt; always inside the screen
/// (upstream cli-rs `media::pip::place`, mirrored verbatim; `size` is the video rows only,
/// and the bottom clamp reserves the 2 chrome rows below the stage).
pub(super) fn pip_place(
    screen: (u16, u16),
    size: (u16, u16),
    moved: Option<(i32, i32)>,
) -> (u16, u16) {
    let (width, height) = (i32::from(screen.0), i32::from(screen.1));
    let (pip, video) = (i32::from(size.0), i32::from(size.1));
    let (left, top) = moved.unwrap_or((width - pip - 2, height - video - 10));
    let left = left.min(width - pip).max(0);
    let top = top.min(height - video - 2).max(0);
    (left as u16, top as u16)
}

pub(super) fn inline_frame_uri(uri: &str, frame: u64) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    uri.hash(&mut hasher);
    format!("video-tile-frame:{:016x}:{frame}", hasher.finish())
}

/// Configurable terminal playback cap (default 12 fps; bounded to avoid flooding the renderer/process table).
pub(super) fn frame_interval() -> std::time::Duration {
    let fps = std::env::var("OPENCODE_TUI_VIDEO_FPS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(12)
        .clamp(1, 15);
    frame_interval_at(fps)
}

#[cfg(test)]
mod tests;
