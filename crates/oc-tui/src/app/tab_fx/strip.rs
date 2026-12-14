//! The horizontal strip's per-tab motion: the pulse under a tab, its number color and glow color.

use super::{StripFx, StripLook, feedback_color, glow_target, ignite};
use crate::app::App;
use crate::theme::{Rgba, Theme, tint};
use crate::ui::tab_pulse::{GLOW_TAIL, PulseColors, Rgbf, TabPulse, Tween, Voice};
use ratatui::buffer::Buffer;

impl App {
    /// One strip tab: update its motion, paint its pulse under the tab, and return the number color.
    #[allow(clippy::too_many_arguments)]
    pub fn strip_tab_fx(
        &mut self,
        buf: &mut Buffer,
        t: &Theme,
        x: u16,
        y: u16,
        width: u16,
        id: &str,
        selected: bool,
        background: Rgba,
        delta: f64,
    ) -> StripLook {
        let animations = self.config.animations();
        let active = self.session_id().map(|s| self.store.root(s));
        let st = self.fx_status(id, active.as_deref());
        let now = self.fx_now();
        let fresh = !self.strip_fx.contains_key(id);
        let fx = self
            .strip_fx
            .entry(id.to_string())
            .or_insert_with(|| StripFx {
                pulse: TabPulse::new(None, true, Voice::default(), Voice::default()),
                glow_level: Tween::new(glow_target(selected && st.attention), 0.2),
                ignition: Tween::new(0.0, 0.7),
                was_running: st.runs,
                prompt: st.prompt_pulse,
            });
        if !fresh {
            fx.pulse.advance(delta);
        }
        // The strip's glow: attention, or an unread tab that is not selected and idle.
        let glows = st.attention || (!selected && !st.busy && st.unread.is_some());
        let v = Voice {
            glow: glows,
            ..st.voice()
        };
        fx.pulse.set(animations, v, v);
        fx.glow_level
            .animate(glow_target(selected && st.attention), now, animations);
        ignite(
            &mut fx.ignition,
            &mut fx.was_running,
            &mut fx.prompt,
            &st,
            now,
            animations,
        );
        let unread_color = t.accent(200);
        let feedback = feedback_color(&st, t);
        let glow_color = tint(
            background,
            feedback.unwrap_or(unread_color),
            fx.glow_level.value(now),
        );
        let base = t.text.base;
        let f = Rgbf::of;
        let c = PulseColors {
            color: f(tint(background, base, 0.45)),
            glow: f(glow_color),
            flash: f(tint(background, base, 0.65)),
            completion: f(unread_color),
        };
        let w = width as usize;
        fx.pulse.render(
            buf,
            x,
            y,
            w,
            f(background),
            &c,
            &c,
            GLOW_TAIL,
            GLOW_TAIL,
            None,
        );
        let sweep = fx.pulse.level(w);
        // `numberColor` of the strip (the selection and activity springs at rest).
        let idle_number = tint(t.text.formfield.base, t.background.raised.base, 0.55);
        let number_base = tint(
            idle_number,
            tint(base, background, 0.25),
            if selected { 1.0 } else { 0.0 },
        );
        let activity = if st.complete { 1.0 } else { 0.0 };
        let color = if st.runs {
            t.interactive(200)
        } else {
            feedback.unwrap_or_else(|| tint(number_base, unread_color, activity))
        };
        StripLook {
            number: tint(color, base, fx.ignition.value(now).max(0.15 * sweep)),
        }
    }

    /// The strip's glow color for title characters (`glowColor()`), when the tab glows.
    pub fn strip_glow_color(
        &self,
        t: &Theme,
        id: &str,
        selected: bool,
        background: Rgba,
    ) -> Option<Rgba> {
        let active = self.session_id().map(|s| self.store.root(s));
        let st = self.fx_status(id, active.as_deref());
        let glows = st.attention || (!selected && !st.busy && st.unread.is_some());
        if !glows {
            return None;
        }
        let level = self
            .strip_fx
            .get(id)
            .map(|f| f.glow_level.value(self.fx_now()))
            .unwrap_or(1.0);
        Some(tint(
            background,
            feedback_color(&st, t).unwrap_or(t.accent(200)),
            level,
        ))
    }
}
