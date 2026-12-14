//! Timing constants and easing/intensity curves of the tab pulse.

pub fn clamp(value: f64) -> f64 {
    value.clamp(0.0, 1.0)
}

pub fn smootherstep(value: f64) -> f64 {
    value * value * value * (value * (value * 6.0 - 15.0) + 10.0)
}

pub(super) const RUN_DURATION: f64 = 2_800.0;
pub(super) const RUN_ATTACK: f64 = 450.0;
pub const RUN_HEAD: f64 = 4.0;
pub const RUN_TAIL: f64 = 18.0;
pub(super) const RUN_FADE_OUT: f64 = 500.0;
pub(super) const COMPLETION_DURATION: f64 = 1_200.0;
pub(super) const COMPLETION_ATTACK: f64 = 0.12;
pub(super) const COMPLETION_OPACITY: f64 = 0.18;
pub(super) const EDGE_FLASH_DURATION: f64 = 800.0;
const EDGE_FLASH_ATTACK: f64 = 0.1;
pub(super) const EDGE_FLASH_OPACITY: f64 = 0.1;
pub(super) const PROMPT_FLASH_SCALE: f64 = 2.0;
pub(super) const GLOW_IGNITION_DURATION: f64 = 600.0;
pub(super) const GLOW_IGNITION_PEAK: f64 = 1.5;
pub(super) const GLOW_IGNITION_ATTACK: f64 = 0.3;
const GLOW_FADE_OUT: f64 = 200.0;
pub(super) const GLOW_RELEASE_DURATION: f64 = 900.0;
const GLOW_RELEASE_ATTACK: f64 = 0.12;
const GLOW_RELEASE_PEAK: f64 = 1.25;
pub const GLOW_TAIL: f64 = 12.0;
pub(super) const GLOW_OPACITY: f64 = 0.16;

pub fn intensity_at(index: f64, front: f64, head: f64, tail: f64) -> f64 {
    let distance = front - index;
    if distance < 0.0 {
        smootherstep(clamp(1.0 + distance / head))
    } else {
        smootherstep(clamp(1.0 - distance / tail))
    }
}

pub fn coast(value: f64) -> f64 {
    let ramp = 0.2;
    if value < ramp {
        return (value * value) / (2.0 * ramp * (1.0 - ramp));
    }
    if value > 1.0 - ramp {
        return 1.0 - ((1.0 - value) * (1.0 - value)) / (2.0 * ramp * (1.0 - ramp));
    }
    (value - ramp / 2.0) / (1.0 - ramp)
}

pub(super) fn fade_out(progress: f64) -> f64 {
    1.0 - smootherstep(progress)
}

/// Rise to peak over the attack fraction, then settle to rest over the remainder.
fn attack_decay(progress: f64, attack: f64, peak: f64, rest: f64) -> f64 {
    if progress < attack {
        peak * smootherstep(clamp(progress / attack))
    } else {
        peak - (peak - rest) * smootherstep(clamp((progress - attack) / (1.0 - attack)))
    }
}

pub fn completion_pulse_opacity(progress: f64) -> f64 {
    attack_decay(progress, COMPLETION_ATTACK, 1.0, 0.0)
}

pub fn glow_ignition_level(progress: f64) -> f64 {
    attack_decay(progress, GLOW_IGNITION_ATTACK, GLOW_IGNITION_PEAK, 1.0)
}

pub(super) fn glow_intensity_at(index: f64, tail: f64) -> f64 {
    smootherstep(clamp(1.0 - (index - 1.0).max(0.0) / tail))
}

pub fn tab_flash_intensity(index: f64, tail: f64) -> f64 {
    glow_intensity_at(index, tail)
}

pub fn unread_glow_intensity(index: f64, width: f64, maximum_tail: f64) -> f64 {
    let tail = maximum_tail.min((width - 2.0).max(1.0));
    glow_intensity_at(index, tail)
}

pub(super) fn glow_release_spread(progress: f64, tail: f64, width: f64) -> f64 {
    tail + smootherstep(progress) * width
}

const GLOW_RELEASE_DRAIN_FRACTION: f64 = GLOW_FADE_OUT / GLOW_RELEASE_DURATION;

pub(super) fn glow_release_drain(progress: f64) -> f64 {
    fade_out(clamp(progress / GLOW_RELEASE_DRAIN_FRACTION))
}

pub(super) fn glow_release_swell(progress: f64) -> f64 {
    attack_decay(progress, GLOW_RELEASE_ATTACK, GLOW_RELEASE_PEAK, 0.0)
}

pub(super) fn edge_flash_shape(progress: f64) -> f64 {
    attack_decay(progress, EDGE_FLASH_ATTACK, 1.0, 0.0)
}
