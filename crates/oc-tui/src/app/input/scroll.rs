//! Transcript scrolling, wheel handling, and jumping between messages.

use crate::app::App;

impl App {
    pub fn scroll(&mut self, up: bool, amount: usize) {
        self.stills.scrolled();
        let Some(sid) = self.session_id().map(|s| s.to_string()) else {
            return;
        };
        let slack = self.views.get(&sid).map(|v| v.nav_slack).unwrap_or(0);
        let max = self
            .transcript_lines
            .saturating_sub(self.transcript_rect.height as usize + slack);
        let v = self.view(&sid);
        v.nav_slack = 0;
        if up {
            v.scroll_from_bottom = (v.scroll_from_bottom.saturating_add(amount)).min(max);
        } else {
            v.scroll_from_bottom = v.scroll_from_bottom.saturating_sub(amount);
        }
        let at_top = self
            .views
            .get(&sid)
            .is_some_and(|v| v.scroll_from_bottom >= max);
        if up && at_top {
            self.fetch_older(&sid);
        }
        self.dirty = true;
    }

    /// One wheel tick on the transcript (OpenTUI `ScrollBox.scrollByWheel`): `scroll.speed` lines
    /// per tick, or the macOS-style acceleration with `scroll.acceleration`; fractions carry over
    /// to the next tick in the same direction.
    pub fn wheel_scroll(&mut self, up: bool) {
        self.stills.scrolled();
        let Some(sid) = self.session_id().map(|s| s.to_string()) else {
            return;
        };
        let slack = self.views.get(&sid).map(|v| v.nav_slack).unwrap_or(0);
        let max = self
            .transcript_lines
            .saturating_sub(self.transcript_rect.height as usize + slack);
        let position = self
            .views
            .get(&sid)
            .map(|v| v.scroll_from_bottom)
            .unwrap_or(0);
        if (up && position >= max) || (!up && position == 0) {
            // At the edge: nothing to scroll (the top still asks for older messages).
            self.scroll(up, 0);
            return;
        }
        let sign = if up { 1.0 } else { -1.0 };
        let speed = if self.config.scroll_acceleration() {
            self.wheel.tick(self.now())
        } else {
            self.config.scroll_speed()
        };
        let mut remainder = self.wheel.remainder;
        if remainder * sign < 0.0 {
            remainder = 0.0;
        }
        remainder += sign * speed;
        let step = remainder.trunc();
        self.scroll(up, step.abs() as usize);
        let moved = self
            .views
            .get(&sid)
            .map(|v| v.scroll_from_bottom.abs_diff(position))
            .unwrap_or(0);
        // An edge clamp keeps no remainder toward the edge it hit.
        self.wheel.remainder = if moved as f64 == step.abs() {
            remainder - step
        } else {
            0.0
        };
    }

    /// Scroll so transcript line `top` is at the viewport top (adds navigation slack).
    pub fn jump_to_line(&mut self, top: usize) {
        self.transcript_complete();
        let Some(sid) = self.session_id().map(|s| s.to_string()) else {
            return;
        };
        let h = self.transcript_rect.height as usize;
        let slack_before = self.views.get(&sid).map(|v| v.nav_slack).unwrap_or(0);
        let lines = self.transcript_lines.saturating_sub(slack_before);
        let slack = (top + h).saturating_sub(lines);
        let total = lines + slack;
        let v = self.view(&sid);
        v.nav_slack = slack;
        v.scroll_from_bottom = total.saturating_sub(h).saturating_sub(top);
        self.dirty = true;
    }

    fn current_top(&self) -> usize {
        let Some(sid) = self.session_id() else {
            return 0;
        };
        let h = self.transcript_rect.height as usize;
        let from_bottom = self
            .views
            .get(sid)
            .map(|v| v.scroll_from_bottom)
            .unwrap_or(0);
        self.transcript_lines
            .saturating_sub(h)
            .saturating_sub(from_bottom)
    }

    /// Scroll so the line `d` lines above the end of the transcript is at the viewport top, without
    /// the line count (adds navigation slack like [`App::jump_to_line`]).
    fn jump_from_bottom(&mut self, d: usize) {
        let Some(sid) = self.session_id().map(|s| s.to_string()) else {
            return;
        };
        let h = self.transcript_rect.height as usize;
        let slack = h.saturating_sub(d);
        let v = self.view(&sid);
        v.nav_slack = slack;
        v.scroll_from_bottom = d + slack - h;
        self.dirty = true;
    }

    /// `session.message.*` navigation between message boundaries.
    pub fn navigate_message(&mut self, id: &str) -> bool {
        let user_only = id.contains(".user.") || id == "session.messages_last_user";
        // A long transcript may still be rendering above the window: look for the target from the
        // bottom first, rendering only as far up as it lies.
        if let Some(sid) = self.session_id().map(|s| s.to_string()) {
            let h = self.transcript_rect.height as usize;
            let (from_bottom, slack) = self
                .views
                .get(&sid)
                .map(|v| (v.scroll_from_bottom, v.nav_slack))
                .unwrap_or((0, 0));
            // Lines from the viewport's top line to the end.
            let top = (from_bottom + h).saturating_sub(slack);
            let found = self.find_mark_from_bottom(|marks| {
                let mut wanted = marks
                    .iter()
                    .filter(|(_, _, u)| !user_only || *u)
                    .map(|(d, _, _)| *d);
                match id {
                    "session.messages_last_user" => wanted.next().map(Some),
                    _ if id.ends_with("next") => marks
                        .iter()
                        .any(|(d, _, _)| *d >= top)
                        .then(|| wanted.rfind(|d| *d < top)),
                    _ => wanted.find(|d| *d > top).map(Some),
                }
            });
            match found {
                Some(Some(d)) => {
                    self.jump_from_bottom(d);
                    return true;
                }
                Some(None) => {
                    let v = self.view(&sid);
                    v.nav_slack = 0;
                    v.scroll_from_bottom = 0;
                    return false;
                }
                None => {}
            }
        }
        self.transcript_complete();
        let top = self.current_top();
        let marks: Vec<usize> = self
            .transcript_marks()
            .iter()
            .filter(|(_, _, u)| !user_only || *u)
            .map(|(l, _, _)| *l)
            .collect();
        let target = match id {
            "session.messages_last_user" => marks.last().copied(),
            _ if id.ends_with("next") => marks.iter().copied().find(|l| *l > top),
            _ => marks.iter().rev().copied().find(|l| *l < top),
        };
        match target {
            Some(t) => {
                self.jump_to_line(t);
                true
            }
            None => {
                if id.ends_with("next")
                    && let Some(sid) = self.session_id().map(|s| s.to_string())
                {
                    let v = self.view(&sid);
                    v.nav_slack = 0;
                    v.scroll_from_bottom = 0;
                }
                false
            }
        }
    }

    /// Jump to a specific message (timeline / "Jump to").
    pub fn jump_to_message(&mut self, message: &str) {
        if let Some(d) = self.find_mark_from_bottom(|marks| {
            marks
                .iter()
                .find(|(_, m, _)| m == message)
                .map(|(d, _, _)| *d)
        }) {
            self.jump_from_bottom(d);
            return;
        }
        self.transcript_complete();
        if let Some((l, _, _)) = self
            .transcript_marks()
            .iter()
            .find(|(_, m, _)| m == message)
            .cloned()
        {
            self.jump_to_line(l);
        }
    }
}
