//! Media viewer state and ffplay-backed audio playback (split from
//! `media` for size): gallery navigation, playback controls, and the
//! audio controller synchronised to the same playhead.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use tokio_util::sync::CancellationToken;

use super::{MediaCache, MediaItem, MediaKind, MediaViewMode};
use crate::api::Client;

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
    /// The session whose whole-media scan this viewer follows, when open
    /// from the gallery; `None` for a single-item viewer.
    pub scan_session: Option<String>,
    /// A background scan is still reading older pages.
    pub scanning: bool,
    pub pip_x: i16,
    pub pip_y: i16,
    /// Scrub seek throttle (mouse seek bar) and hover column within the bar.
    pub seek_throttle: super::SeekThrottle,
    pub seek_hover: Option<u16>,
    pub seek_scrubbing: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AudioDesired {
    pub(super) uri: String,
    pub(super) directory: Option<String>,
    pub(super) prefer_server: bool,
    pub(super) position_ms: u64,
    pub(super) volume: u8,
    pub(super) muted: bool,
    pub(super) looping: bool,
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
    pub(crate) fn with_binary(binary: OsString) -> Self {
        Self {
            active: None,
            binary: Some(binary),
            unavailable_for: None,
            error_pending: false,
        }
    }

    pub(super) fn reconcile(
        &mut self,
        desired: Option<AudioDesired>,
        client: Client,
        cache: Arc<MediaCache>,
    ) {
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

    pub(super) fn take_error(&mut self) -> bool {
        std::mem::take(&mut self.error_pending)
    }
}

impl Drop for MediaAudio {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(super) async fn play_audio(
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
            scan_session: None,
            scanning: false,
            pip_x: 0,
            pip_y: 0,
            seek_throttle: super::SeekThrottle::new(std::time::Duration::ZERO),
            seek_hover: None,
            seek_scrubbing: false,
        }
    }

    /// Follows a growing gallery (upstream viewer `update_items`): keeps the
    /// current item by its source identity, preserving playback and zoom.
    pub fn update_items(&mut self, items: Vec<MediaItem>, scanning: bool) {
        let current = self.items.get(self.index).cloned();
        self.items = items;
        self.scanning = scanning;
        self.index = current
            .and_then(|cur| {
                self.items
                    .iter()
                    .position(|item| super::media_source_key(item) == super::media_source_key(&cur))
            })
            .unwrap_or_else(|| self.index.min(self.items.len().saturating_sub(1)));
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
    /// Seeks to an absolute position (seek-bar scrub applies through the throttle).
    pub fn seek_to(&mut self, time_ms: u64) {
        self.position_ms = time_ms;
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
