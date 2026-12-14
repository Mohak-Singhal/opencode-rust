//! `component/tab-pulse.tsx` (2.2.5): the session-tab activity pulse. A one-row strip of background cells (or, with
//! an edge, half-block separator cells) that a running session sweeps across, that flashes when a run starts, stops
//! or a prompt arrives, glows while the tab is unread or needs attention, and pulses once when a run completes.
//! Since #60338 every pulse spans the full tab (rail) width.
//!
//! The state machines and the per-cell color math are a direct port; colors are blended in 0..1 floats like
//! OpenTUI's `RGBA` and rounded to 8 bits when drawn.

mod colors;
mod curves;
mod stages;
mod state;
mod tween;

use ratatui::buffer::Buffer;
use ratatui::style::Color;

pub use colors::{Rgbf, blend_tab_pulse_color};
use curves::{GLOW_OPACITY, glow_intensity_at, glow_release_spread};
pub use curves::{
    GLOW_TAIL, RUN_HEAD, RUN_TAIL, clamp, coast, completion_pulse_opacity, glow_ignition_level,
    intensity_at, smootherstep, tab_flash_intensity, unread_glow_intensity,
};
use state::PulseState;
pub use tween::Tween;

/// The inputs of one pulse voice.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Voice {
    pub active: bool,
    pub prompt_pulse: u64,
    pub complete: bool,
    pub glow: bool,
}

/// Which half-block separator a pulse draws, if any (`edge`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    /// `▄`: the lower half is this tab's top, the upper half the previous tab's bottom.
    Above,
    /// `▀`: below the last tab.
    Below,
}

/// The colors a pulse blends (`color`, `glowColor`, `flashColor`, `completionColor` and the `outer*` ones).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PulseColors {
    pub color: Rgbf,
    pub glow: Rgbf,
    pub flash: Rgbf,
    pub completion: Rgbf,
}

/// `TabPulseRenderable`.
#[derive(Clone, Debug)]
pub struct TabPulse {
    enabled: bool,
    edge: Option<Edge>,
    inner: PulseState,
    outer: PulseState,
    /// The last level reported to `onLevel` (quantized to 1/32).
    last_level: f64,
}

impl TabPulse {
    pub fn new(edge: Option<Edge>, enabled: bool, inner: Voice, outer: Voice) -> TabPulse {
        TabPulse {
            enabled,
            edge,
            inner: PulseState::new(enabled, inner),
            outer: PulseState::new(enabled && edge.is_some(), outer),
            last_level: 0.0,
        }
    }

    /// Apply the current props (`enabled`, then the inner and outer voices).
    pub fn set(&mut self, enabled: bool, inner: Voice, outer: Voice) {
        if enabled != self.enabled {
            self.enabled = enabled;
            self.inner.set_enabled(enabled);
            self.outer.set_enabled(enabled && self.edge.is_some());
        }
        self.inner.set(inner);
        self.outer.set(outer);
    }

    /// Whether the pulse animates (`animationFps` is set).
    pub fn live(&self) -> bool {
        self.inner.live() || self.outer.live()
    }

    /// `onAnimationTick(deltaTime)` (milliseconds).
    pub fn advance(&mut self, delta: f64) {
        self.inner.advance(delta);
        self.outer.advance(delta);
    }

    /// `onLevel`: the running sweep's intensity at the tab number's cell (index 1), quantized to 1/32.
    pub fn level(&mut self, width: usize) -> f64 {
        let running = self.inner.running();
        let level = if running == 0.0 || width == 0 {
            0.0
        } else {
            let f = self.inner.fronts(width as f64);
            intensity_at(1.0, f[0], RUN_HEAD, RUN_TAIL)
                .max(intensity_at(1.0, f[1], RUN_HEAD, RUN_TAIL))
                * running
        };
        let quantized = (level * 32.0).round() / 32.0;
        self.last_level = quantized;
        quantized
    }

    /// `renderSelf`: paint `width` cells at (`x`, `y`). Nothing is drawn while every stage is idle (the cells keep
    /// what is underneath). Without an edge a cell gets the blended background; with one, the half block with the
    /// inner color as its foreground and the outer one as its background.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &self,
        buf: &mut Buffer,
        x: u16,
        y: u16,
        width: usize,
        background: Rgbf,
        inner: &PulseColors,
        outer: &PulseColors,
        glow_tail: f64,
        outer_glow_tail: f64,
        flash_tail: Option<f64>,
    ) {
        if width == 0 {
            return;
        }
        let (i, o) = (&self.inner, &self.outer);
        let (running, completion, flash, glow_level, release) = (
            i.running(),
            i.completion(),
            i.flash(),
            i.glow_level(),
            i.glow_release_progress(),
        );
        let (o_running, o_completion, o_flash, o_glow_level, o_release) = (
            o.running(),
            o.completion(),
            o.flash(),
            o.glow_level(),
            o.glow_release_progress(),
        );
        if glow_level == 0.0
            && release.is_none()
            && running == 0.0
            && completion == 0.0
            && flash == 0.0
            && o_glow_level == 0.0
            && o_release.is_none()
            && o_running == 0.0
            && o_completion == 0.0
            && o_flash == 0.0
        {
            return;
        }
        let w = width as f64;
        let fronts = (running != 0.0).then(|| i.fronts(w));
        let o_fronts = (o_running != 0.0).then(|| o.fronts(w));
        let glow_tail = glow_tail.min((w - 2.0).max(1.0));
        let o_glow_tail = outer_glow_tail.min((w - 2.0).max(1.0));
        let swell = i.glow_release_swell();
        let spread = if swell == 0.0 {
            0.0
        } else {
            glow_release_spread(release.unwrap_or(0.0), glow_tail, w)
        };
        let o_swell = o.glow_release_swell();
        let o_spread = if o_swell == 0.0 {
            0.0
        } else {
            glow_release_spread(o_release.unwrap_or(0.0), o_glow_tail, w)
        };
        let flash_tail = flash_tail.map(|t| t.min((w - 2.0).max(1.0)));
        let area = buf.area;
        for index in 0..width {
            let cx = x as usize + index;
            if cx >= area.right() as usize
                || y >= area.bottom()
                || y < area.top()
                || cx < area.left() as usize
            {
                continue;
            }
            let k = index as f64;
            let sweep = |f: Option<[f64; 2]>, r: f64| match f {
                None => 0.0,
                Some(f) => {
                    intensity_at(k, f[0], RUN_HEAD, RUN_TAIL)
                        .max(intensity_at(k, f[1], RUN_HEAD, RUN_TAIL))
                        * 0.14
                        * r
                }
            };
            let glow = (if glow_level == 0.0 {
                0.0
            } else {
                glow_intensity_at(k, glow_tail) * GLOW_OPACITY * glow_level
            })
            .max(if swell == 0.0 {
                0.0
            } else {
                glow_intensity_at(k, spread) * GLOW_OPACITY * swell
            });
            let fl = match flash_tail {
                None => flash,
                Some(t) => flash * tab_flash_intensity(k, t),
            };
            let c = blend_tab_pulse_color(
                background,
                inner.glow,
                inner.color,
                inner.flash,
                inner.completion,
                glow,
                sweep(fronts, running),
                fl,
                completion,
            );
            let cell = &mut buf[(cx as u16, y)];
            let Some(edge) = self.edge else {
                cell.set_symbol(" ");
                cell.set_fg(Color::Reset);
                cell.set_bg(c.color());
                continue;
            };
            let o_glow = (if o_glow_level == 0.0 {
                0.0
            } else {
                glow_intensity_at(k, o_glow_tail) * GLOW_OPACITY * o_glow_level
            })
            .max(if o_swell == 0.0 {
                0.0
            } else {
                glow_intensity_at(k, o_spread) * GLOW_OPACITY * o_swell
            });
            let o_fl = match flash_tail {
                None => o_flash,
                Some(t) => o_flash * tab_flash_intensity(k, t),
            };
            let oc = blend_tab_pulse_color(
                background,
                outer.glow,
                outer.color,
                outer.flash,
                outer.completion,
                o_glow,
                sweep(o_fronts, o_running),
                o_fl,
                o_completion,
            );
            cell.set_symbol(if edge == Edge::Above { "▄" } else { "▀" });
            cell.set_fg(c.color());
            cell.set_bg(oc.color());
        }
    }
}

#[cfg(test)]
mod tests;
