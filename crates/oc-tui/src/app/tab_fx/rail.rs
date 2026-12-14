//! The vertical rail's per-tab motion: pulses, number color and glow for one tab.

use super::{RailFx, RailLook, feedback_color, glow_target, ignite};
use crate::app::App;
use crate::theme::{Rgba, Theme, tint};
use crate::ui::tab_pulse::{Edge, GLOW_TAIL, PulseColors, Rgbf, TabPulse, Tween, Voice};
use ratatui::buffer::Buffer;

impl App {
    /// One rail tab: update its motion, paint its pulses, and return its colors. `y` is the title row; the separator
    /// above is drawn when `above` is inside the rail, the one below only for the last tab.
    #[allow(clippy::too_many_arguments)]
    pub fn rail_tab_fx(
        &mut self,
        buf: &mut Buffer,
        t: &Theme,
        x: u16,
        y: u16,
        width: u16,
        id: &str,
        prev: Option<&str>,
        last: bool,
        selected: bool,
        tab_bg: Rgba,
        delta: f64,
        clip: (u16, u16),
    ) -> RailLook {
        let animations = self.config.animations();
        let active = self.session_id().map(|s| self.store.root(s));
        let st = self.fx_status(id, active.as_deref());
        let pst = prev
            .map(|p| self.fx_status(p, active.as_deref()))
            .unwrap_or_default();
        let prev_selected = prev.is_some() && prev == active.as_deref();
        let now = self.fx_now();
        let fresh = !self.rail_fx.contains_key(id);
        // OpenTUI's solid renderer constructs an element with its id only and then applies each prop through its
        // setter, so a tab mounting while it runs starts its sweep with the edge flash, and a glowing one ignites.
        // `createNumberIgnition` starts from the mount state; the title and number glows ease in from 0.
        let fx = self
            .rail_fx
            .entry(id.to_string())
            .or_insert_with(|| RailFx {
                above: TabPulse::new(Some(Edge::Above), true, Voice::default(), Voice::default()),
                below: TabPulse::new(Some(Edge::Below), true, Voice::default(), Voice::default()),
                title: TabPulse::new(None, true, Voice::default(), Voice::default()),
                detail: TabPulse::new(None, true, Voice::default(), Voice::default()),
                glow_level: Tween::new(glow_target(selected && st.attention), 0.2),
                prev_glow_level: Tween::new(glow_target(prev_selected && pst.attention), 0.2),
                number_glow: Tween::new(0.0, 0.4),
                title_glow: Tween::new(0.0, 0.4),
                ignition: Tween::new(0.0, 0.7),
                was_running: st.runs,
                prompt: st.prompt_pulse,
                last_hue: None,
                last_prev_hue: None,
            });
        // A tab mounted this frame starts from its mount state (no time passed under it).
        if !fresh {
            for p in [&mut fx.above, &mut fx.below, &mut fx.title, &mut fx.detail] {
                p.advance(delta);
            }
        }
        let v = st.voice();
        fx.above.set(animations, v, pst.voice());
        fx.below.set(animations, v, Voice::default());
        fx.title.set(animations, v, v);
        fx.detail.set(animations, v, v);
        fx.glow_level
            .animate(glow_target(selected && st.attention), now, animations);
        fx.prev_glow_level
            .animate(glow_target(prev_selected && pst.attention), now, animations);
        fx.number_glow.animate(
            if st.attention || st.unread == Some("error") || st.complete {
                1.0
            } else {
                0.0
            },
            now,
            animations,
        );
        fx.title_glow
            .animate(if st.glows { 1.0 } else { 0.0 }, now, animations);
        ignite(
            &mut fx.ignition,
            &mut fx.was_running,
            &mut fx.prompt,
            &st,
            now,
            animations,
        );

        // `glowHue`, latched so a resolving glow fades in the hue it lit with.
        let unread_color = t.accent(200);
        let hue = match feedback_color(&st, t) {
            Some(f) => *fx.last_hue.insert(f),
            None if st.unread.is_some() => *fx.last_hue.insert(unread_color),
            None => fx.last_hue.unwrap_or(unread_color),
        };
        let prev_hue = match feedback_color(&pst, t) {
            Some(f) => *fx.last_prev_hue.insert(f),
            None if pst.unread.is_some() => *fx.last_prev_hue.insert(unread_color),
            None => fx.last_prev_hue.unwrap_or(unread_color),
        };
        let background = t.background.raised.base;
        let pulse_bg = tint(background, tab_bg, tab_bg.a as f64 / 255.0);
        let glow_level = fx.glow_level.value(now);
        let prev_glow_level = fx.prev_glow_level.value(now);
        let f = Rgbf::of;
        let base = t.text.base;
        let w = width as usize;
        let inside = |row: u16| row >= clip.0 && row < clip.1;
        // The separator above (`top=-1`, `▄`): the lower half is this tab, the upper half the previous one.
        let sep_lower = tint(background, hue, 0.12 * glow_level);
        let sep_upper = tint(background, prev_hue, 0.1 * prev_glow_level);
        if let Some(row) = y.checked_sub(1).filter(|r| inside(*r)) {
            let inner = PulseColors {
                color: f(tint(background, base, 0.05)),
                glow: f(sep_lower),
                flash: f(tint(background, base, 0.22)),
                completion: f(sep_lower),
            };
            let outer = PulseColors {
                color: f(tint(background, base, 0.04)),
                glow: f(sep_upper),
                flash: f(tint(background, base, 0.18)),
                completion: f(sep_upper),
            };
            fx.above.render(
                buf,
                x,
                row,
                w,
                f(background),
                &inner,
                &outer,
                8.0,
                5.0,
                Some(8.0),
            );
        }
        // Below the last tab (`top=2`, `▀`).
        if last && inside(y + 2) {
            let glow = tint(background, hue, 0.1 * glow_level);
            let inner = PulseColors {
                color: f(tint(background, base, 0.04)),
                glow: f(glow),
                flash: f(tint(background, base, 0.18)),
                completion: f(glow),
            };
            let outer = PulseColors {
                color: f(tint(background, base, 0.006)),
                glow: f(background),
                flash: f(tint(background, base, 0.18)),
                completion: f(background),
            };
            fx.below.render(
                buf,
                x,
                y + 2,
                w,
                f(background),
                &inner,
                &outer,
                8.0,
                5.0,
                Some(8.0),
            );
        }
        // The title row (its `onLevel` is the sweep level under the number) and the detail row.
        let glow_color = tint(pulse_bg, hue, 0.45 * glow_level);
        if inside(y) {
            let c = PulseColors {
                color: f(tint(pulse_bg, base, 0.25)),
                glow: f(glow_color),
                flash: f(tint(pulse_bg, base, 0.7)),
                completion: f(glow_color),
            };
            fx.title.render(
                buf,
                x,
                y,
                w,
                f(pulse_bg),
                &c,
                &c,
                GLOW_TAIL,
                GLOW_TAIL,
                Some(8.0),
            );
        }
        let sweep = fx.title.level(w);
        if inside(y + 1) {
            let detail_glow = tint(pulse_bg, hue, 0.25 * glow_level);
            let c = PulseColors {
                color: f(tint(pulse_bg, base, 0.13)),
                glow: f(detail_glow),
                flash: f(tint(pulse_bg, base, 0.42)),
                completion: f(detail_glow),
            };
            fx.detail
                .render(buf, x, y + 1, w, f(pulse_bg), &c, &c, 10.0, 10.0, Some(8.0));
        }
        // `numberColor`.
        let idle_number = tint(t.text.formfield.base, background, 0.55);
        let number_base = tint(
            idle_number,
            tint(base, pulse_bg, 0.25),
            if selected { 1.0 } else { 0.0 },
        );
        let color = feedback_color(&st, t)
            .unwrap_or_else(|| tint(number_base, hue, fx.number_glow.value(now)));
        let running = if st.runs { t.interactive(200) } else { color };
        let ignition = fx.ignition.value(now);
        let number = if sweep == 0.0 {
            tint(running, base, ignition)
        } else {
            tint(running, base, ignition.max(0.35 * sweep))
        };
        RailLook {
            number,
            title_glow: (fx.title_glow.value(now), glow_color),
        }
    }
}
