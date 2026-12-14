//! Unit tests.

use super::colors::Rgbf;
use super::curves::{
    COMPLETION_ATTACK, GLOW_IGNITION_ATTACK, GLOW_IGNITION_PEAK, GLOW_TAIL, RUN_HEAD, RUN_TAIL,
    coast, completion_pulse_opacity, glow_ignition_level, intensity_at, smootherstep,
    unread_glow_intensity,
};
use super::tween::Tween;
use super::*;
use crate::theme::Rgba;
use ratatui::buffer::Buffer;
use ratatui::style::Color;

// tab-pulse.test.tsx: the shared helpers.
#[test]
fn shapes_match_upstream() {
    assert_eq!(smootherstep(0.0), 0.0);
    assert_eq!(smootherstep(1.0), 1.0);
    assert!((coast(0.5) - 0.5).abs() < 1e-12);
    assert_eq!(completion_pulse_opacity(0.0), 0.0);
    assert!((completion_pulse_opacity(COMPLETION_ATTACK) - 1.0).abs() < 1e-12);
    assert!((glow_ignition_level(GLOW_IGNITION_ATTACK) - GLOW_IGNITION_PEAK).abs() < 1e-12);
    assert!((glow_ignition_level(1.0) - 1.0).abs() < 1e-12);
    // The sweep peaks at its front and fades over the head ahead and the tail behind.
    assert_eq!(intensity_at(10.0, 10.0, RUN_HEAD, RUN_TAIL), 1.0);
    assert_eq!(intensity_at(14.0, 10.0, RUN_HEAD, RUN_TAIL), 0.0);
    assert_eq!(intensity_at(-8.0, 10.0, RUN_HEAD, RUN_TAIL), 0.0);
    // The unread glow falls off from the second cell over at most 12 cells (fewer on a narrow tab).
    assert_eq!(unread_glow_intensity(1.0, 40.0, GLOW_TAIL), 1.0);
    assert_eq!(unread_glow_intensity(13.0, 40.0, GLOW_TAIL), 0.0);
    assert_eq!(unread_glow_intensity(4.0, 5.0, GLOW_TAIL), 0.0);
}

#[test]
fn a_run_sweeps_flashes_and_completes() {
    let bg = Rgbf::of(Rgba::rgb(20, 20, 20));
    let white = Rgbf::of(Rgba::rgb(255, 255, 255));
    let colors = PulseColors {
        color: white,
        glow: white,
        flash: white,
        completion: white,
    };
    let mut p = TabPulse::new(None, true, Voice::default(), Voice::default());
    assert!(!p.live());
    let mut buf = Buffer::empty(ratatui::layout::Rect::new(0, 0, 30, 1));
    p.render(
        &mut buf, 0, 0, 30, bg, &colors, &colors, GLOW_TAIL, GLOW_TAIL, None,
    );
    assert_eq!(buf[(0, 0)].bg, Color::Reset, "idle pulses draw nothing");
    p.set(
        true,
        Voice {
            active: true,
            ..Default::default()
        },
        Voice::default(),
    );
    assert!(p.live());
    // The run's attack takes 450 ms; the start flash lasts 800 ms.
    p.advance(450.0);
    assert_eq!(p.inner.running(), 1.0);
    assert!(p.inner.flash() > 0.0);
    p.advance(400.0);
    assert_eq!(p.inner.flash(), 0.0);
    p.render(
        &mut buf, 0, 0, 30, bg, &colors, &colors, GLOW_TAIL, GLOW_TAIL, None,
    );
    let lit: Vec<u16> = (0..30).filter(|x| buf[(*x, 0)].bg != bg.color()).collect();
    assert!(!lit.is_empty() && lit.len() < 30, "{lit:?}");
    // Stopping fades the run out over 500 ms; the completion pulse waits for `complete`.
    p.set(true, Voice::default(), Voice::default());
    p.set(
        true,
        Voice {
            complete: true,
            ..Default::default()
        },
        Voice::default(),
    );
    assert!(p.inner.completion.active());
    p.advance(1_200.0);
    assert!(!p.live());
    assert_eq!(p.level(30), 0.0);
}

#[test]
fn edges_draw_half_blocks_and_glows_hold_without_animations() {
    let bg = Rgbf::of(Rgba::rgb(20, 20, 20));
    let hue = Rgbf::of(Rgba::rgb(250, 178, 131));
    let colors = PulseColors {
        color: hue,
        glow: hue,
        flash: hue,
        completion: hue,
    };
    let mut p = TabPulse::new(
        Some(Edge::Above),
        false,
        Voice {
            glow: true,
            ..Default::default()
        },
        Voice::default(),
    );
    let mut buf = Buffer::empty(ratatui::layout::Rect::new(0, 0, 20, 1));
    p.render(
        &mut buf,
        0,
        0,
        20,
        bg,
        &colors,
        &colors,
        8.0,
        5.0,
        Some(8.0),
    );
    assert_eq!(buf[(0, 0)].symbol(), "▄");
    assert_eq!(buf[(0, 0)].bg, bg.color());
    assert_ne!(buf[(1, 0)].fg, bg.color());
    // Past the tail the glow is gone.
    assert_eq!(buf[(15, 0)].fg, bg.color());
    p.set(false, Voice::default(), Voice::default());
    assert!(!p.live());
    let mut t = Tween::new(0.0, 0.7);
    t.jump(0.85);
    t.animate(0.0, 1000.0, true);
    assert_eq!(t.value(1000.0), 0.85);
    assert!((t.value(1350.0) - 0.425).abs() < 1e-9);
    assert_eq!(t.value(1700.0), 0.0);
}
