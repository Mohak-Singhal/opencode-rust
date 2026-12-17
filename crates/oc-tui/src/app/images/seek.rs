use super::*;

impl App {
    /// The open media viewer's mutable state (dialog only; PiP scrubbing is not supported).
    pub(in crate::app) fn media_viewer_mut(
        &mut self,
    ) -> Option<&mut super::super::media::MediaViewer> {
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
    pub(in crate::app) fn seek_push(&mut self, time_ms: u64) {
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
    pub(in crate::app) fn seek_land(&mut self, time_ms: u64) {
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
    pub(in crate::app) fn seek_mouse(&mut self, m: crossterm::event::MouseEvent) -> bool {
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
        let seconds = super::super::media::seek_time_at(col, rect.width, duration as f64 / 1000.0);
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
}
