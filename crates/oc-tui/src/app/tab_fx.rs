//! The per-tab motion of `component/session-tabs.tsx` (2.2.5): the `TabPulse`s of the vertical rail (the separators
//! above each tab and below the last, the title row, the detail row; #60338 made them span the full rail width) and
//! of the horizontal strip, the number color's ignition and sweep brightening, and the glow levels and hues.
//!
//! Each tab's state lives while the tab is drawn in that layout (a remount in upstream starts it over). The pulses
//! advance by the time between frames: upstream ticks them at 20 fps by elapsed time, so both show the same state at
//! the same moment within a frame.

mod rail;
mod shimmer;
mod strip;

pub use shimmer::TitleShimmer;

use super::App;
use crate::theme::{Rgba, Theme, tint};
use crate::ui::tab_pulse::{GLOW_TAIL, TabPulse, Tween, Voice};
use std::time::Instant;

/// A tab's status as `session-tabs.tsx` derives it (`statuses()`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FxStatus {
    pub attention: bool,
    pub unread: Option<&'static str>,
    pub busy: bool,
    pub prompt_pulse: u64,
    /// `sessionTabComplete(unread, busy)`.
    pub complete: bool,
    /// `busy && !attention`.
    pub runs: bool,
    pub glows: bool,
}

impl FxStatus {
    fn voice(&self) -> Voice {
        Voice {
            active: self.runs,
            prompt_pulse: self.prompt_pulse,
            complete: self.complete && !self.attention,
            glow: self.glows,
        }
    }
}

/// `tabFeedbackColor`.
pub fn feedback_color(st: &FxStatus, t: &Theme) -> Option<Rgba> {
    if st.attention {
        return Some(t.accent(200));
    }
    if st.unread == Some("error") {
        return Some(t.text.feedback.error.base);
    }
    None
}

/// The vertical rail's state for one tab.
#[derive(Clone, Debug)]
pub struct RailFx {
    pub above: TabPulse,
    pub below: TabPulse,
    pub title: TabPulse,
    pub detail: TabPulse,
    glow_level: Tween,
    prev_glow_level: Tween,
    number_glow: Tween,
    title_glow: Tween,
    ignition: Tween,
    was_running: bool,
    prompt: u64,
    last_hue: Option<Rgba>,
    last_prev_hue: Option<Rgba>,
}

/// The horizontal strip's state for one tab.
#[derive(Clone, Debug)]
pub struct StripFx {
    pub pulse: TabPulse,
    glow_level: Tween,
    ignition: Tween,
    was_running: bool,
    prompt: u64,
}

/// `createGlowLevel`: 0.7 while dimmed (the selected tab needing attention), else 1, over 0.2 s.
fn glow_target(dimmed: bool) -> f64 {
    if dimmed { 0.7 } else { 1.0 }
}

/// `createNumberIgnition`: a run starting or stopping, or a new prompt, lights the number (0.85) and lets it fade
/// over 0.7 s.
fn ignite(
    ignition: &mut Tween,
    was_running: &mut bool,
    prompt: &mut u64,
    st: &FxStatus,
    now: f64,
    animations: bool,
) {
    if st.runs != *was_running || st.prompt_pulse != *prompt {
        ignition.jump(0.85);
        ignition.animate(0.0, now, animations);
    }
    *was_running = st.runs;
    *prompt = st.prompt_pulse;
}

/// What the rail draws for one tab this frame.
pub struct RailLook {
    pub number: Rgba,
    /// `titleGlow` level and its color (`glowColor()`), for `glowTextColor`.
    pub title_glow: (f64, Rgba),
}

/// What the strip draws for one tab this frame.
pub struct StripLook {
    pub number: Rgba,
}

impl App {
    /// Milliseconds on the motion clock.
    pub fn fx_now(&self) -> f64 {
        self.start.elapsed().as_secs_f64() * 1000.0
    }

    /// The time since the last frame's motion step, and start a new step.
    pub fn fx_step(&mut self) -> f64 {
        let now = Instant::now();
        let delta = self
            .fx_last
            .map(|l| now.duration_since(l).as_secs_f64() * 1000.0)
            .unwrap_or(0.0);
        self.fx_last = Some(now);
        delta
    }

    /// The status `session-tabs.tsx` computes for a tab (`statuses()`), `active` being the routed tab.
    pub fn fx_status(&self, id: &str, active: Option<&str>) -> FxStatus {
        let st = self.tab_status(id);
        let attention = st.attention.is_some();
        // `isUnread` reads the root session only, also for the routed one.
        let unread = self.store.session(id).and_then(|s| {
            let idle = s.time.idle?;
            if s.time.viewed.is_some_and(|v| idle <= v) {
                return None;
            }
            Some(if s.outcome.as_deref() == Some("failed") {
                "error"
            } else {
                "activity"
            })
        });
        FxStatus {
            attention,
            unread,
            busy: st.busy,
            prompt_pulse: self.prompt_pulses.get(id).copied().unwrap_or(0),
            complete: unread == Some("activity") && !st.busy,
            runs: st.busy && !attention,
            glows: attention || (Some(id) != active && !st.busy && unread.is_some()),
        }
    }

    /// `isUnread`: the session went idle after it was last viewed.
    pub fn session_unread(&self, id: &str) -> bool {
        self.store.session(id).is_some_and(|s| {
            s.time
                .idle
                .is_some_and(|idle| s.time.viewed.is_none_or(|v| idle > v))
        })
    }

    /// The viewed-state acknowledgement (`context/session-tabs.tsx`): while the terminal has focus, the routed
    /// session's root, once unread, is reported viewed up to its idle time (`POST /api/session/:id/view`), once
    /// per watermark; a failure retries after 250 ms, doubling up to 5 s. It runs with tabs disabled too.
    pub fn acknowledge_view(&mut self) {
        if self.view_focus != Some(true) {
            return;
        }
        if let Some(at) = self.view_retry.0 {
            if Instant::now() < at {
                return;
            }
            self.view_retry.0 = None;
        }
        let Some(sid) = self
            .session_id()
            .filter(|s| *s != "dummy")
            .map(|s| s.to_string())
        else {
            return;
        };
        let root = self.store.root(&sid);
        let Some(idle) = self.store.session(&root).and_then(|s| s.time.idle) else {
            return;
        };
        if !self.session_unread(&root) || self.view_acked.get(&root) == Some(&idle) {
            return;
        }
        self.view_acked.insert(root.clone(), idle);
        let c = self.client.clone();
        let r2 = root.clone();
        self.spawn(
            async move { c.view(&r2, idle).await },
            move |app, r| match r {
                Ok(()) => app.view_retry = (None, 0),
                Err(_) => {
                    if app.view_acked.get(&root) != Some(&idle) {
                        return;
                    }
                    app.view_acked.remove(&root);
                    if app.view_retry.0.is_some() {
                        return;
                    }
                    let delay = (250u64 << app.view_retry.1.min(10)).min(5_000);
                    app.view_retry = (
                        Some(Instant::now() + std::time::Duration::from_millis(delay)),
                        app.view_retry.1 + 1,
                    );
                }
            },
        );
    }

    /// Whether a tab pulse or a tab motion still moves.
    pub fn tab_fx_animating(&self) -> bool {
        let now = self.fx_now();
        self.rail_fx.values().any(|f| {
            f.above.live()
                || f.below.live()
                || f.title.live()
                || f.detail.live()
                || f.ignition.moving(now)
                || f.glow_level.moving(now)
                || f.number_glow.moving(now)
                || f.title_glow.moving(now)
        }) || self
            .strip_fx
            .values()
            .any(|f| f.pulse.live() || f.ignition.moving(now) || f.glow_level.moving(now))
            || self
                .rail_shimmer
                .values()
                .chain(self.strip_shimmer.values())
                .any(|s| s.animating())
    }
}

/// `glowTextColor(base, glow, index, width, level)`: a title character over the glow tinges toward it.
pub fn glow_text_color(base: Rgba, glow: Rgba, index: usize, width: usize, level: f64) -> Rgba {
    tint(
        base,
        glow,
        0.12 * crate::ui::tab_pulse::unread_glow_intensity(index as f64, width as f64, GLOW_TAIL)
            * level,
    )
}
