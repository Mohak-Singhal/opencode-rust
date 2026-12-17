use super::*;

/// The time a click at `column` of a seek bar `width` cells wide seeks to: the first
/// column is the start, the last the end (upstream cli-rs `media::seek::time_at`).
pub fn seek_time_at(column: u16, width: u16, duration: f64) -> f64 {
    if width > 1 {
        f64::from(column.min(width - 1)) / f64::from(width - 1) * duration
    } else {
        0.0
    }
}

/// The playhead's column for `time` (upstream cli-rs `media::seek::head`).
pub fn seek_head(time: f64, width: u16, duration: f64) -> u16 {
    if duration > 0.0 && width > 0 {
        ((time.clamp(0.0, duration) / duration) * f64::from(width - 1)).round() as u16
    } else {
        0
    }
}

/// `posterTime` (upstream cli-rs `media::tile`): where a video's poster frame is taken.
pub fn poster_time(duration: f64) -> f64 {
    if duration < 3.0 {
        0.0
    } else {
        (duration * 0.1).min(30.0)
    }
}

/// `format_duration` (upstream cli-rs `media::tile`): `m:ss`, or `h:mm:ss` at an hour+.
pub fn format_duration(seconds: f64) -> String {
    let total = seconds.max(0.0).round() as u64;
    let clock = format!("{}:{:02}", (total / 60) % 60, total % 60);
    if total >= 3600 {
        format!("{}:{clock:0>5}", total / 3600)
    } else {
        clock
    }
}

/// Bar geometry for the viewer seek row: `(offset of the bar from the line start, bar width)`.
/// `wu` is the dialog usable width; the row is inset left and right with elapsed/total clocks.
pub fn seek_bar_layout(wu: usize, elapsed: &str, total: &str) -> Option<(usize, u16)> {
    let inset = crate::ui::dialog::DIALOG_INSET;
    let reserved = inset * 2 + elapsed.chars().count() + total.chars().count() + 2;
    let bar = wu.saturating_sub(reserved);
    if bar < 4 {
        return None;
    }
    Some((inset + elapsed.chars().count() + 1, bar as u16))
}

/// Minimum spacing between applied seeks while scrubbing (upstream `SEEK_INTERVAL`).
const SEEK_INTERVAL: std::time::Duration = std::time::Duration::from_millis(120);

/// Scrub seek throttle (upstream cli-rs `media::seek::Throttle`, in millisecond domain):
/// applies the latest pushed time at most once per interval (120 ms, or twice the last
/// apply's duration upstream — port applies are O(1) state sets, so the interval floor
/// governs), never applies the same time twice in a row, and always lands the last push
/// once its scheduled time arrives. `push`/`flush`/`take_due` return the time to apply now.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SeekThrottle {
    pending: Option<u64>,
    last: Option<u64>,
    next: Option<std::time::Instant>,
    due: Option<std::time::Instant>,
    rest: std::time::Duration,
}

impl SeekThrottle {
    pub fn new(rest: std::time::Duration) -> Self {
        Self {
            pending: None,
            last: None,
            next: None,
            due: None,
            rest,
        }
    }

    pub fn pending(&self) -> Option<u64> {
        self.pending
    }

    pub fn last(&self) -> Option<u64> {
        self.last
    }

    /// When the pending seek is scheduled to apply, if a timer is outstanding.
    pub fn due(&self) -> Option<std::time::Instant> {
        self.due
    }

    pub fn push(&mut self, time_ms: u64, now: std::time::Instant) -> Option<u64> {
        self.pending = Some(time_ms);
        // Without a rest, a scheduled call keeps its time; with one, each push restarts the wait.
        if self.due.is_some() && self.rest.is_zero() {
            return None;
        }
        self.due = None;
        let wait = self
            .next
            .map_or(std::time::Duration::ZERO, |next| {
                next.saturating_duration_since(now)
            })
            .max(self.rest);
        if wait.is_zero() {
            return self.flush(time_ms, now);
        }
        self.due = Some(now + wait);
        None
    }

    /// Timer fired: apply the pending seek if it is due.
    pub fn take_due(&mut self, now: std::time::Instant) -> Option<u64> {
        let due = self.due?;
        if now < due {
            return None;
        }
        self.due = None;
        let time = self.pending?;
        self.flush(time, now)
    }

    /// Applies `time_ms` now, dropping any pending seek; `None` when it repeats the last apply.
    pub fn flush(&mut self, time_ms: u64, now: std::time::Instant) -> Option<u64> {
        self.cancel();
        if self.last == Some(time_ms) {
            return None;
        }
        self.last = Some(time_ms);
        self.next = Some(now + SEEK_INTERVAL);
        Some(time_ms)
    }

    pub fn cancel(&mut self) {
        self.due = None;
        self.pending = None;
    }

    /// Forgets the last time, once something else may have moved the player.
    pub fn reset(&mut self) {
        self.last = None;
    }
}

pub(in crate::app) fn inline_frame_uri(uri: &str, frame: u64) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    uri.hash(&mut hasher);
    format!("video-tile-frame:{:016x}:{frame}", hasher.finish())
}

/// Configurable terminal playback cap (default 12 fps; bounded to avoid flooding the renderer/process table).
pub(in crate::app) fn frame_interval() -> std::time::Duration {
    let fps = std::env::var("OPENCODE_TUI_VIDEO_FPS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(12)
        .clamp(1, 15);
    frame_interval_at(fps)
}
