//! Animation stages: one-shot envelopes and gated attack/sustain/release stages.

/// A one-shot animation clock: `level()` follows `shape` over `duration`, scaled by the value passed to start.
#[derive(Clone, Debug)]
pub(super) struct Envelope {
    pub(super) clock: Option<f64>,
    pub(super) scale: f64,
    pub(super) duration: f64,
    pub(super) shape: fn(f64) -> f64,
}

impl Envelope {
    pub(super) fn new(duration: f64, shape: fn(f64) -> f64) -> Envelope {
        Envelope {
            clock: None,
            scale: 1.0,
            duration,
            shape,
        }
    }
    pub(super) fn start(&mut self, scale: f64) {
        if self.clock.is_some() {
            return;
        }
        self.clock = Some(0.0);
        self.scale = scale;
    }
    pub(super) fn restart(&mut self, scale: f64) {
        self.clock = Some(0.0);
        self.scale = scale;
    }
    pub(super) fn stop(&mut self) {
        self.clock = None;
    }
    pub(super) fn advance(&mut self, delta: f64) {
        let Some(c) = self.clock else { return };
        let c = c + delta;
        self.clock = if c >= self.duration { None } else { Some(c) };
    }
    pub(super) fn active(&self) -> bool {
        self.clock.is_some()
    }
    pub(super) fn level(&self) -> f64 {
        match self.clock {
            None => 0.0,
            Some(c) => self.scale * (self.shape)(c / self.duration),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Phase {
    Idle,
    Attack,
    Sustain,
    Release,
}

/// A gated stage: trigger runs the attack and holds sustain at 1; release fades from the level at note-off.
#[derive(Clone, Debug)]
pub(super) struct Gated {
    pub(super) phase: Phase,
    pub(super) clock: f64,
    pub(super) release_scale: f64,
    pub(super) attack: (f64, fn(f64) -> f64),
    pub(super) release: (f64, fn(f64) -> f64),
}

impl Gated {
    pub(super) fn new(
        attack: (f64, fn(f64) -> f64),
        release: (f64, fn(f64) -> f64),
        sustain: bool,
    ) -> Gated {
        Gated {
            phase: if sustain { Phase::Sustain } else { Phase::Idle },
            clock: 0.0,
            release_scale: 1.0,
            attack,
            release,
        }
    }
    pub(super) fn trigger(&mut self) {
        self.phase = Phase::Attack;
        self.clock = 0.0;
    }
    pub(super) fn release(&mut self) {
        if self.phase == Phase::Idle {
            return;
        }
        self.release_scale = self.level();
        self.phase = Phase::Release;
        self.clock = 0.0;
    }
    pub(super) fn settle(&mut self, sustain: bool) {
        self.phase = if sustain { Phase::Sustain } else { Phase::Idle };
        self.clock = 0.0;
    }
    pub(super) fn advance(&mut self, delta: f64) {
        if matches!(self.phase, Phase::Idle | Phase::Sustain) {
            return;
        }
        self.clock += delta;
        let duration = if self.phase == Phase::Attack {
            self.attack.0
        } else {
            self.release.0
        };
        if self.clock < duration {
            return;
        }
        self.phase = if self.phase == Phase::Attack {
            Phase::Sustain
        } else {
            Phase::Idle
        };
        self.clock = 0.0;
    }
    pub(super) fn level(&self) -> f64 {
        match self.phase {
            Phase::Idle => 0.0,
            Phase::Sustain => 1.0,
            Phase::Attack => (self.attack.1)(self.clock / self.attack.0),
            Phase::Release => self.release_scale * (self.release.1)(self.clock / self.release.0),
        }
    }
    pub(super) fn animating(&self) -> bool {
        matches!(self.phase, Phase::Attack | Phase::Release)
    }
    pub(super) fn idle(&self) -> bool {
        self.phase == Phase::Idle
    }
    pub(super) fn release_progress(&self) -> Option<f64> {
        (self.phase == Phase::Release).then(|| self.clock / self.release.0)
    }
}
