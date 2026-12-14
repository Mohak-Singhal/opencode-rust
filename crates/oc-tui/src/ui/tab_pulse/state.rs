//! State machine of one pulse voice (sweep, completion, flash and glow).

use super::Voice;
use super::curves::{
    COMPLETION_DURATION, COMPLETION_OPACITY, EDGE_FLASH_DURATION, EDGE_FLASH_OPACITY,
    GLOW_IGNITION_DURATION, GLOW_RELEASE_DURATION, PROMPT_FLASH_SCALE, RUN_ATTACK, RUN_DURATION,
    RUN_FADE_OUT, RUN_HEAD, RUN_TAIL, coast, completion_pulse_opacity, edge_flash_shape, fade_out,
    glow_ignition_level, glow_release_drain, glow_release_swell, smootherstep,
};
use super::stages::{Envelope, Gated};

#[derive(Clone, Debug)]
pub(super) struct PulseState {
    pub(super) enabled: bool,
    pub(super) v: Voice,
    pub(super) completion_pending: bool,
    pub(super) sweep_clock: f64,
    pub(super) run: Gated,
    pub(super) glow: Gated,
    pub(super) completion: Envelope,
    pub(super) flash: Envelope,
}

impl PulseState {
    pub(super) fn new(enabled: bool, v: Voice) -> PulseState {
        let mut s = PulseState {
            enabled,
            v,
            completion_pending: false,
            sweep_clock: 0.0,
            run: Gated::new((RUN_ATTACK, smootherstep), (RUN_FADE_OUT, fade_out), false),
            // A glow that exists at mount holds sustain without an ignition flash, even when animations are off.
            glow: Gated::new(
                (GLOW_IGNITION_DURATION, glow_ignition_level),
                (GLOW_RELEASE_DURATION, glow_release_drain),
                v.glow,
            ),
            completion: Envelope::new(COMPLETION_DURATION, completion_pulse_opacity),
            flash: Envelope::new(EDGE_FLASH_DURATION, edge_flash_shape),
        };
        if s.enabled && s.v.active {
            s.run.trigger();
        }
        s
    }

    pub(super) fn live(&self) -> bool {
        self.enabled
            && (self.v.active
                || self.run.animating()
                || self.glow.animating()
                || self.completion.active()
                || self.flash.active())
    }
    pub(super) fn running(&self) -> f64 {
        self.run.level()
    }
    pub(super) fn completion(&self) -> f64 {
        self.completion.level() * COMPLETION_OPACITY
    }
    pub(super) fn flash(&self) -> f64 {
        self.flash.level() * EDGE_FLASH_OPACITY
    }
    pub(super) fn glow_level(&self) -> f64 {
        self.glow.level()
    }
    pub(super) fn glow_release_progress(&self) -> Option<f64> {
        self.glow.release_progress()
    }
    pub(super) fn glow_release_swell(&self) -> f64 {
        let Some(progress) = self.glow.release_progress() else {
            return 0.0;
        };
        glow_release_swell(progress) * self.glow.release_scale.max(1.0)
    }

    pub(super) fn set_enabled(&mut self, value: bool) {
        if value == self.enabled {
            return;
        }
        self.enabled = value;
        if !value {
            self.run.settle(false);
            self.glow.settle(self.v.glow);
            self.completion.stop();
            self.flash.stop();
            self.completion_pending = false;
        } else if self.v.active {
            self.run.trigger();
        }
    }

    fn set_active(&mut self, value: bool) {
        if value == self.v.active {
            return;
        }
        self.v.active = value;
        if !self.enabled {
            return;
        }
        if value {
            self.sweep_clock = 0.0;
            self.run.trigger();
            self.completion.stop();
            self.completion_pending = false;
        } else {
            self.run.release();
            self.completion_pending = true;
        }
        self.flash.start(1.0);
    }

    fn set_prompt_pulse(&mut self, value: u64) {
        if value == self.v.prompt_pulse {
            return;
        }
        self.v.prompt_pulse = value;
        if self.enabled {
            self.flash.restart(PROMPT_FLASH_SCALE);
        }
    }

    fn set_complete(&mut self, value: bool) {
        if value == self.v.complete {
            return;
        }
        self.v.complete = value;
        if !value {
            self.completion.stop();
            self.completion_pending = false;
        }
        if value && self.completion_pending {
            self.completion_pending = false;
            if self.enabled {
                self.completion.start(1.0);
            }
        }
    }

    fn set_glow(&mut self, value: bool) {
        if value == self.v.glow {
            return;
        }
        self.v.glow = value;
        if !self.enabled {
            self.glow.settle(value);
            return;
        }
        if value {
            self.glow.trigger();
        } else {
            self.glow.release();
        }
    }

    /// The setters in the order the renderable's props apply them.
    pub(super) fn set(&mut self, v: Voice) {
        self.set_active(v.active);
        self.set_prompt_pulse(v.prompt_pulse);
        self.set_complete(v.complete);
        self.set_glow(v.glow);
    }

    pub(super) fn advance(&mut self, delta: f64) {
        if !self.live() {
            return;
        }
        // The sweep keeps coasting from note-on through the release fade.
        if !self.run.idle() {
            self.sweep_clock += delta;
        }
        self.run.advance(delta);
        self.glow.advance(delta);
        self.completion.advance(delta);
        self.flash.advance(delta);
        if !self.completion_pending {
            return;
        }
        if self.v.complete {
            self.completion_pending = false;
            self.completion.start(1.0);
            return;
        }
        if self.run.release_progress().is_none() {
            self.completion_pending = false;
        }
    }

    pub(super) fn fronts(&self, width: f64) -> [f64; 2] {
        let cycles = self.sweep_clock / RUN_DURATION;
        let progress = cycles % 1.0;
        let start = -RUN_HEAD;
        let end = width - 1.0 + RUN_TAIL;
        let second = if cycles < 0.5 {
            0.0
        } else {
            (cycles + 0.5) % 1.0
        };
        [
            start + coast(progress) * (end - start),
            start + coast(second) * (end - start),
        ]
    }
}
