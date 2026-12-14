//! Value tween easing toward a target.

/// `tween` (`ui/animation.ts`): a value easing (smoothstep) toward its target over `duration` seconds; with
/// animations off it jumps.
#[derive(Clone, Copy, Debug)]
pub struct Tween {
    from: f64,
    target: f64,
    started: f64,
    duration: f64,
}

impl Tween {
    pub fn new(value: f64, duration: f64) -> Tween {
        Tween {
            from: value,
            target: value,
            started: 0.0,
            duration,
        }
    }

    pub fn value(&self, now: f64) -> f64 {
        let progress = ((now - self.started) / 1000.0 / self.duration.max(0.001)).clamp(0.0, 1.0);
        let eased = progress * progress * (3.0 - 2.0 * progress);
        self.from + (self.target - self.from) * eased
    }

    pub fn moving(&self, now: f64) -> bool {
        self.value(now) != self.target
    }

    /// `animate(next)` at `now` (milliseconds); `enabled` false jumps.
    pub fn animate(&mut self, next: f64, now: f64, enabled: bool) {
        if next == self.target {
            return;
        }
        if !enabled {
            return self.jump(next);
        }
        self.from = self.value(now);
        self.target = next;
        self.started = now;
    }

    pub fn jump(&mut self, next: f64) {
        self.from = next;
        self.target = next;
    }
}
