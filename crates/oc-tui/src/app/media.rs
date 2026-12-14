//! Stored media references (`experimental.media_blob`, #60116): `util/media.ts` (`createMediaCache`,
//! `isMissingMedia`), `prompt/codec.ts` (`restoredPromptInput`) and `prompt/restore.ts` (`usePromptRestore`).
//!
//! The transcript store reads messages and the inbox with `X-OpenCode-Capabilities: experimental-media-uri`, so a
//! server that keeps media in blobs sends `media:<hash>` refs instead of inline bytes. A ref's bytes are read once
//! (`GET /api/experimental/media/<hash>`) and cached by hash; restoring a sent prompt reads them back into `data:`
//! URIs first.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use base64::Engine as _;
use parking_lot::Mutex;
use serde_json::Value;

use super::{App, Toast};
use crate::api::Client;
use crate::api::types::{Content, Message};
use crate::state::PromptInfo;
use tokio_util::sync::CancellationToken;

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

/// Gallery navigation and playback controls shared by the viewer and picture-in-picture surface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaViewer {
    pub items: Vec<MediaItem>,
    pub index: usize,
    pub playing: bool,
    pub pip: bool,
    pub zoom: u8,
    pub position_ms: u64,
    /// Synthetic graphics-store URI for the decoded current video frame.
    pub frame_uri: Option<String>,
    pub frame_loading: bool,
    pub duration_ms: Option<u64>,
    pub volume: u8,
    pub muted: bool,
    pub looping: bool,
    pub view_mode: MediaViewMode,
    pub pan_x: i16,
    pub pan_y: i16,
    pub show_info: bool,
    pub show_keys: bool,
    pub pip_x: i16,
    pub pip_y: i16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AudioDesired {
    uri: String,
    directory: Option<String>,
    prefer_server: bool,
    position_ms: u64,
    volume: u8,
    muted: bool,
    looping: bool,
}

struct AudioSession {
    desired: AudioDesired,
    started_at: Instant,
    cancel: CancellationToken,
    failed: Arc<std::sync::atomic::AtomicBool>,
}

/// Optional ffplay-backed audio track. Video frames remain on the graphics path; this controller synchronizes the
/// audio process with the same playhead state and tears it down on pause, seek, navigation, or viewer close.
#[derive(Default)]
pub struct MediaAudio {
    active: Option<AudioSession>,
    binary: Option<OsString>,
    unavailable_for: Option<String>,
    error_pending: bool,
}

impl MediaAudio {
    #[cfg(test)]
    pub(super) fn with_binary(binary: OsString) -> Self {
        Self {
            active: None,
            binary: Some(binary),
            unavailable_for: None,
            error_pending: false,
        }
    }

    fn reconcile(&mut self, desired: Option<AudioDesired>, client: Client, cache: Arc<MediaCache>) {
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.failed.load(std::sync::atomic::Ordering::Acquire))
        {
            if let Some(active) = &self.active {
                self.unavailable_for = Some(active.desired.uri.clone());
            }
            self.stop();
            self.error_pending = true;
        }
        let Some(desired) = desired.filter(|d| !d.muted && d.volume > 0) else {
            self.stop();
            return;
        };
        if self.unavailable_for.as_deref() == Some(desired.uri.as_str()) {
            return;
        }
        if self
            .unavailable_for
            .as_deref()
            .is_some_and(|uri| uri != desired.uri)
        {
            self.unavailable_for = None;
        }
        if let Some(active) = &self.active {
            let expected = active
                .desired
                .position_ms
                .saturating_add(active.started_at.elapsed().as_millis() as u64);
            if active.desired.uri == desired.uri
                && active.desired.looping == desired.looping
                && active.desired.volume == desired.volume
                && expected.abs_diff(desired.position_ms) < 900
            {
                return;
            }
        }
        self.stop();
        let binary = self
            .binary
            .clone()
            .or_else(|| std::env::var_os("OPENCODE_TUI_FFPLAY"))
            .unwrap_or_else(|| OsString::from("ffplay"));
        let cancel = CancellationToken::new();
        let task_cancel = cancel.clone();
        let task_desired = desired.clone();
        let failed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let task_failed = failed.clone();
        tokio::spawn(async move {
            if play_audio(binary, task_desired, client, cache, task_cancel)
                .await
                .is_err()
            {
                task_failed.store(true, std::sync::atomic::Ordering::Release);
            }
        });
        self.active = Some(AudioSession {
            desired,
            started_at: Instant::now(),
            cancel,
            failed,
        });
    }

    pub fn stop(&mut self) {
        if let Some(active) = self.active.take() {
            active.cancel.cancel();
        }
    }

    fn take_error(&mut self) -> bool {
        std::mem::take(&mut self.error_pending)
    }
}

impl Drop for MediaAudio {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn play_audio(
    binary: OsString,
    desired: AudioDesired,
    client: Client,
    cache: Arc<MediaCache>,
    cancel: CancellationToken,
) -> anyhow::Result<()> {
    use std::process::Stdio;
    use tokio::process::Command;
    let (path, remove) = audio_path(&desired, &client, &cache).await?;
    let mut command = Command::new(binary);
    command
        .args(["-nodisp", "-autoexit", "-loglevel", "error", "-volume"])
        .arg(desired.volume.to_string());
    if desired.looping {
        // ffplay uses -loop 0 for infinite playback (ffmpeg's -stream_loop flag is not accepted here).
        command.args(["-loop", "0"]);
    }
    if desired.position_ms > 0 {
        command.args([
            "-ss",
            &format!("{:.3}", desired.position_ms as f64 / 1000.0),
        ]);
    }
    command
        .arg("-i")
        .arg(&path)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            if remove {
                let _ = tokio::fs::remove_file(path).await;
            }
            return Err(error.into());
        }
    };
    tokio::select! {
        _ = cancel.cancelled() => { let _ = child.kill().await; }
        status = child.wait() => {
            let status = status?;
            if !status.success() {
                if remove { let _ = tokio::fs::remove_file(path).await; }
                anyhow::bail!("ffplay exited unsuccessfully");
            }
        }
    }
    if remove {
        let _ = tokio::fs::remove_file(path).await;
    }
    Ok(())
}

async fn audio_path(
    desired: &AudioDesired,
    client: &Client,
    cache: &Arc<MediaCache>,
) -> anyhow::Result<(PathBuf, bool)> {
    let bytes = match crate::graphics::decode::source_of(&desired.uri) {
        crate::graphics::decode::Source::File(path) if path.exists() && !desired.prefer_server => {
            return Ok((path, false));
        }
        crate::graphics::decode::Source::File(path) => Some(
            client
                .fs_read(&path.to_string_lossy(), desired.directory.as_deref())
                .await?,
        ),
        crate::graphics::decode::Source::Bytes(bytes) => Some(bytes),
        crate::graphics::decode::Source::Media(_) => {
            Some(cache.read(client, &desired.uri).await?.as_ref().clone())
        }
        crate::graphics::decode::Source::Remote(url) => Some(
            reqwest::get(url)
                .await?
                .error_for_status()?
                .bytes()
                .await?
                .to_vec(),
        ),
        crate::graphics::decode::Source::Invalid => anyhow::bail!("Unsupported audio source"),
    }
    .ok_or_else(|| anyhow::anyhow!("Audio source has no bytes"))?;
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    desired.uri.hash(&mut hasher);
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .hash(&mut hasher);
    let extension = desired
        .uri
        .rsplit_once('.')
        .map(|(_, ext)| ext.split(['?', '#']).next().unwrap_or("mp4"))
        .filter(|ext| ext.len() <= 8 && ext.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or("mp4");
    let path =
        std::env::temp_dir().join(format!("oc-tui-audio-{:016x}.{extension}", hasher.finish()));
    tokio::fs::write(&path, bytes).await?;
    Ok((path, true))
}

impl MediaViewer {
    pub fn new(items: Vec<MediaItem>, initial: usize) -> Self {
        Self {
            index: initial.min(items.len().saturating_sub(1)),
            items,
            playing: false,
            pip: false,
            zoom: 1,
            position_ms: 0,
            frame_uri: None,
            frame_loading: false,
            duration_ms: None,
            volume: 100,
            muted: false,
            looping: false,
            view_mode: MediaViewMode::Fit,
            pan_x: 0,
            pan_y: 0,
            show_info: false,
            show_keys: false,
            pip_x: 0,
            pip_y: 0,
        }
    }
    pub fn step(&mut self, delta: isize) {
        let len = self.items.len() as isize;
        if len > 0 {
            self.index = (self.index as isize + delta).rem_euclid(len) as usize;
            self.playing = false;
            self.position_ms = 0;
            self.frame_uri = None;
            self.duration_ms = None;
            self.pan_x = 0;
            self.pan_y = 0;
        }
    }
    pub fn current_is_video(&self) -> bool {
        self.items
            .get(self.index)
            .is_some_and(|item| item.kind == MediaKind::Video)
    }
    pub fn current_is_image(&self) -> bool {
        self.items
            .get(self.index)
            .is_some_and(|item| item.kind == MediaKind::Image)
    }
    pub fn seek(&mut self, delta_ms: i64) {
        self.position_ms = (self.position_ms as i64).saturating_add(delta_ms).max(0) as u64;
        self.frame_uri = None;
    }
    pub fn toggle_play(&mut self) {
        if self
            .duration_ms
            .is_some_and(|duration| duration > 0 && self.position_ms >= duration)
        {
            self.position_ms = 0;
            self.invalidate_frame();
        }
        self.playing = !self.playing;
    }
    pub fn toggle_pip(&mut self) {
        self.pip = !self.pip;
    }
    pub fn stop(&mut self) {
        self.playing = false;
        self.position_ms = 0;
        self.invalidate_frame();
    }
    pub fn zoom(&mut self, delta: i8) {
        self.zoom = (self.zoom as i16 + delta as i16).clamp(1, 8) as u8;
    }

    pub fn step_frame(&mut self, delta: i8) {
        self.playing = false;
        self.seek((delta as i64) * 33);
    }

    pub fn change_volume(&mut self, delta: i8) {
        self.volume = (self.volume as i16 + delta as i16 * 10).clamp(0, 100) as u8;
        self.muted = self.volume == 0;
    }

    pub fn jump_percent(&mut self, percent: u8) {
        if let Some(duration) = self.duration_ms {
            self.position_ms = duration.saturating_mul(percent.min(100) as u64) / 100;
            self.invalidate_frame();
        }
    }

    pub fn pan(&mut self, dx: i16, dy: i16) {
        self.pan_x = self.pan_x.saturating_add(dx).clamp(-100, 100);
        self.pan_y = self.pan_y.saturating_add(dy).clamp(-100, 100);
    }

    pub fn move_pip(&mut self, dx: i16, dy: i16) {
        self.pip_x = self.pip_x.saturating_add(dx).clamp(-100, 100);
        self.pip_y = self.pip_y.saturating_add(dy).clamp(-100, 100);
    }

    pub fn reset_view(&mut self) {
        self.zoom = 1;
        self.view_mode = MediaViewMode::Fit;
        self.pan_x = 0;
        self.pan_y = 0;
    }

    pub fn cycle_view(&mut self) {
        self.view_mode = match self.view_mode {
            MediaViewMode::Fit => MediaViewMode::Fill,
            MediaViewMode::Fill => MediaViewMode::Actual,
            MediaViewMode::Actual => MediaViewMode::Fit,
        };
    }

    pub fn invalidate_frame(&mut self) {
        self.frame_uri = None;
    }
}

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
            let w = (area.width / 3).max(18).min(area.width);
            let h = (area.height / 3).max(8).min(area.height);
            let left = area
                .right()
                .saturating_sub(w + 2)
                .saturating_add_signed(viewer.pip_x)
                .clamp(area.x, area.right().saturating_sub(w));
            let top = area
                .bottom()
                .saturating_sub(h + 2)
                .saturating_add_signed(viewer.pip_y)
                .clamp(area.y, area.bottom().saturating_sub(h));
            ratatui::layout::Rect::new(left, top, w, h)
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
            if viewer.view_mode == MediaViewMode::Actual {
                let (px, py) = self.gfx.cell_pixels();
                let natural_w = (crop.width.div_ceil(px)).min(rect.width as u32).max(1) as u16;
                let natural_h = (crop.height.div_ceil(py)).min(rect.height as u32).max(1) as u16;
                let stage = ratatui::layout::Rect::new(
                    rect.x + rect.width.saturating_sub(natural_w) / 2,
                    rect.y + rect.height.saturating_sub(natural_h) / 2,
                    natural_w,
                    natural_h,
                );
                self.gfx.draw(buf, &Arc::new(crop), stage, fit, rect);
            } else {
                self.gfx.draw(buf, &Arc::new(crop), rect, fit, rect);
            }
        }
        if pip && !area.is_empty() {
            let label = if viewer.playing { "▶" } else { "Ⅱ" };
            let x = area.right().saturating_sub(10);
            let y = area.bottom().saturating_sub(2);
            buf.set_string(
                x,
                y,
                format!("{label} · /media.pip.toggle · /media.pip.expand · /media.pip.close"),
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

fn frame_interval_at(fps: u64) -> std::time::Duration {
    std::time::Duration::from_millis(1000 / fps.clamp(1, 15))
}

/// The blob hash of a `media:<64 lowercase hex>` ref (`mediaHashFromUri`).
pub fn media_hash(uri: &str) -> Option<&str> {
    let hash = uri.strip_prefix("media:")?;
    (hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then_some(hash)
}

/// `createMediaCache`: bytes by hash; a hash names its bytes, so entries stay valid across reconnects. Concurrent
/// reads of one hash share a request; a failed read is not cached.
/// One cached media read.
pub type MediaCell = Arc<tokio::sync::OnceCell<Arc<Vec<u8>>>>;

#[derive(Default)]
pub struct MediaCache {
    cells: Mutex<HashMap<String, MediaCell>>,
}

impl MediaCache {
    /// The cached bytes of a ref, if read already.
    pub fn peek(&self, uri: &str) -> Option<Arc<Vec<u8>>> {
        let hash = media_hash(uri)?;
        self.cells.lock().get(hash).and_then(|c| c.get().cloned())
    }

    pub async fn read(&self, client: &Client, uri: &str) -> anyhow::Result<Arc<Vec<u8>>> {
        let Some(hash) = media_hash(uri) else {
            anyhow::bail!("Not a media ref: {uri}")
        };
        let cell = self
            .cells
            .lock()
            .entry(hash.to_string())
            .or_default()
            .clone();
        let bytes = cell
            .get_or_try_init(|| async { client.media_get(hash).await.map(Arc::new) })
            .await?;
        Ok(bytes.clone())
    }
}

/// `isMissingMedia`: the server answered that the blob is gone (404 `FileNotFoundError`), as opposed to a failure
/// where it may still exist.
pub fn is_missing_media(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<crate::api::ApiError>()
        .is_some_and(|e| e.tag == "FileNotFoundError")
}

/// What a restore read gave for one file.
enum Read {
    Bytes(Arc<Vec<u8>>),
    Missing,
}

impl App {
    /// `usePromptRestore`: a sent prompt for the composer, with its `media:` images read back as `data:` URIs.
    /// Reading first means a failed read changes nothing, and the draft owns its bytes before the server releases
    /// the blob. An image the server no longer has is left out with a warning; `allow_missing: false` (a fork)
    /// fails instead. Any other failed read fails, since that image may still exist. Without refs `then` runs now.
    pub fn restore_prompt(
        &mut self,
        message: &Message,
        allow_missing: bool,
        then: impl FnOnce(&mut App, anyhow::Result<PromptInfo>) + Send + 'static,
    ) {
        let prompt = super::restore::restored_prompt(message);
        let refs: Vec<(usize, String)> = prompt
            .files
            .iter()
            .enumerate()
            .filter_map(|(i, f)| {
                f.get("uri")
                    .and_then(Value::as_str)
                    .filter(|u| media_hash(u).is_some())
                    .map(|u| (i, u.to_string()))
            })
            .collect();
        if refs.is_empty() {
            then(self, Ok(prompt));
            return;
        }
        let mimes: Vec<Option<String>> = message
            .files
            .iter()
            .flatten()
            .map(|f| f.mime.clone())
            .collect();
        let (client, media) = (self.client.clone(), self.media.clone());
        self.spawn(
            async move {
                let reads = refs.iter().map(|(_, uri)| {
                    let (client, media) = (client.clone(), media.clone());
                    async move {
                        match media.read(&client, uri).await {
                            Ok(bytes) => Ok(Read::Bytes(bytes)),
                            Err(e) if allow_missing && is_missing_media(&e) => Ok(Read::Missing),
                            Err(e) => Err(e),
                        }
                    }
                });
                let results = futures::future::try_join_all(reads).await?;
                Ok(refs.into_iter().map(|(i, _)| i).zip(results).collect::<Vec<(usize, Read)>>())
            },
            move |app, r| {
                let reads = match r {
                    Ok(reads) => reads,
                    Err(e) => return then(app, Err(e)),
                };
                let mut prompt = prompt;
                let mut missing = 0;
                let mut drop = Vec::new();
                for (i, read) in reads {
                    match read {
                        Read::Bytes(bytes) => {
                            let mime = mimes.get(i).cloned().flatten().unwrap_or_else(|| "application/octet-stream".into());
                            let data = base64::engine::general_purpose::STANDARD.encode(bytes.as_slice());
                            prompt.files[i]["uri"] = Value::String(format!("data:{mime};base64,{data}"));
                        }
                        Read::Missing => {
                            missing += 1;
                            drop.push(i);
                        }
                    }
                }
                for i in drop.into_iter().rev() {
                    prompt.files.remove(i);
                }
                if missing > 0 {
                    let message = if missing == 1 {
                        "An image in this message is no longer stored, so it can't be restored".to_string()
                    } else {
                        format!("{missing} images in this message are no longer stored, so they can't be restored")
                    };
                    app.toast(Toast::new("warning", message));
                }
                then(app, Ok(prompt));
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_refs() {
        let hash = "e".repeat(64);
        assert_eq!(media_hash(&format!("media:{hash}")), Some(hash.as_str()));
        assert_eq!(media_hash(&format!("media:{}", "E".repeat(64))), None);
        assert_eq!(media_hash("media:abc"), None);
        assert_eq!(media_hash("data:image/png;base64,AA"), None);
    }

    #[test]
    fn media_model_classifies_collects_and_navigates() {
        assert_eq!(media_kind(None, Some("clip.MP4")), Some(MediaKind::Video));
        assert_eq!(
            media_kind(Some("image/png"), Some("anything")),
            Some(MediaKind::Image)
        );
        assert_eq!(media_kind(None, Some("notes.txt")), None);
        let mut viewer = MediaViewer::new(
            vec![
                MediaItem {
                    id: "a".into(),
                    kind: MediaKind::Image,
                    mime: "image/png".into(),
                    uri: "data:image/png;base64,AA==".into(),
                    name: Some("a.png".into()),
                    directory: None,
                },
                MediaItem {
                    id: "b".into(),
                    kind: MediaKind::Video,
                    mime: "video/mp4".into(),
                    uri: "file:///b.mp4".into(),
                    name: Some("b.mp4".into()),
                    directory: None,
                },
            ],
            0,
        );
        viewer.step(-1);
        assert_eq!(viewer.index, 1);
        viewer.seek(-4000);
        assert_eq!(viewer.position_ms, 0);
        viewer.seek(5000);
        viewer.duration_ms = Some(10_000);
        viewer.jump_percent(70);
        assert_eq!(viewer.position_ms, 7_000);
        viewer.step_frame(1);
        assert_eq!(viewer.position_ms, 7_033);
        viewer.change_volume(-4);
        assert_eq!(viewer.volume, 60);
        viewer.cycle_view();
        assert_eq!(viewer.view_mode, MediaViewMode::Fill);
        viewer.pan(10, -10);
        assert_eq!((viewer.pan_x, viewer.pan_y), (10, -10));
        viewer.toggle_play();
        viewer.toggle_pip();
        viewer.zoom(2);
        assert_eq!(
            (viewer.position_ms, viewer.playing, viewer.pip, viewer.zoom),
            (7033, true, true, 3)
        );
        viewer.stop();
        assert_eq!((viewer.position_ms, viewer.playing), (0, false));
    }

    #[test]
    fn collection_includes_user_attachments_and_tool_media() {
        let user: Message = serde_json::from_value(serde_json::json!({
            "id":"m1", "type":"user", "files":[
                {"name":"clip.mp4","mime":"video/mp4","uri":"data:video/mp4;base64,AA=="},
                {"name":"notes.txt","mime":"text/plain","uri":"data:text/plain;base64,AA=="}
            ]
        }))
        .unwrap();
        let tool: Message = serde_json::from_value(serde_json::json!({
            "id":"m2", "type":"assistant", "content":[{"type":"tool","id":"t1","name":"read","state":{"status":"completed","content":[{"type":"file","name":"result.png","mime":"image/png","uri":"media:eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"}]}}]
        })).unwrap();
        let items = collect_media(&[user, tool]);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].kind, MediaKind::Video);
        assert_eq!(items[1].kind, MediaKind::Image);
        assert!(items[1].id.contains(":tool:t1:"));
    }

    #[test]
    fn video_fps_cap_is_bounded_and_time_based() {
        assert_eq!(frame_interval_at(0), std::time::Duration::from_millis(1000));
        assert_eq!(frame_interval_at(12), std::time::Duration::from_millis(83));
        assert_eq!(frame_interval_at(120), std::time::Duration::from_millis(66));
    }

    #[tokio::test]
    async fn ffmpeg_frame_enters_the_terminal_graphics_store() {
        use std::process::Stdio;
        let root = std::env::temp_dir().join(format!("oc-tui-video-{}.mp4", std::process::id()));
        let generated = tokio::process::Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=16x16:d=1",
                "-frames:v",
                "1",
                "-c:v",
                "mpeg4",
                "-y",
            ])
            .arg(&root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        if generated.is_err() || !generated.as_ref().is_ok_and(|status| status.success()) {
            return; // ffmpeg is an optional runtime dependency.
        }
        let client = Client::new("http://127.0.0.1:1", None, "/tmp");
        let decoded = decode_video_frame(
            root.to_string_lossy().to_string(),
            0,
            None,
            false,
            client,
            Arc::new(MediaCache::default()),
            true,
        )
        .await
        .unwrap();
        assert!(decoded.png.starts_with(b"\x89PNG\r\n\x1a\n"));
        let mut graphics = crate::graphics::store::Store::default();
        graphics.resolve("video-frame:test", Some(&decoded.png));
        let frame = graphics
            .ready("video-frame:test")
            .expect("frame should be renderable by the terminal graphics path");
        assert_eq!((frame.width, frame.height), (16, 16));
        let _ = std::fs::remove_file(root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn audio_player_uses_playback_state_and_cleans_up_on_cancel() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("oc-tui-audio-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let binary = root.join("ffplay");
        let args = root.join("args");
        std::fs::write(
            &binary,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nexec /bin/sleep 30\n",
                args.display()
            ),
        )
        .unwrap();
        let mut permissions = std::fs::metadata(&binary).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&binary, permissions).unwrap();

        let desired = AudioDesired {
            uri: "data:video/mp4;base64,AA==".into(),
            directory: None,
            prefer_server: false,
            position_ms: 1_250,
            volume: 60,
            muted: false,
            looping: true,
        };
        let cancel = CancellationToken::new();
        let task = tokio::spawn(play_audio(
            binary.into_os_string(),
            desired,
            Client::new("http://127.0.0.1:1", None, "/tmp"),
            Arc::new(MediaCache::default()),
            cancel.clone(),
        ));
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while !args.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let parameters = std::fs::read_to_string(&args).unwrap();
        assert!(parameters.lines().any(|line| line == "-loop"));
        assert!(parameters.lines().any(|line| line == "0"));
        assert!(parameters.lines().any(|line| line == "-volume"));
        assert!(parameters.lines().any(|line| line == "60"));
        assert!(parameters.lines().any(|line| line == "1.250"));
        let input = parameters.lines().collect::<Vec<_>>();
        let input_path =
            std::path::Path::new(input[input.iter().position(|arg| *arg == "-i").unwrap() + 1]);
        assert!(input_path.exists());
        cancel.cancel();
        task.await.unwrap().unwrap();
        assert!(
            !input_path.exists(),
            "temporary media input is removed after child exit"
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
