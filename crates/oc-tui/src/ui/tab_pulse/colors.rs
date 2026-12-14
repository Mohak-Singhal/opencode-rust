//! Float RGBA colors and the per-cell pulse color blend.

use crate::theme::Rgba;
use ratatui::style::Color;

/// A color as OpenTUI's float RGBA.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rgbf {
    pub r: f64,
    pub g: f64,
    pub b: f64,
}

impl Rgbf {
    pub fn of(c: Rgba) -> Rgbf {
        Rgbf {
            r: c.r as f64 / 255.0,
            g: c.g as f64 / 255.0,
            b: c.b as f64 / 255.0,
        }
    }

    /// The terminal color OpenTUI writes for these floats.
    pub fn color(self) -> Color {
        let q = |v: f64| (v * 255.0).round().clamp(0.0, 255.0) as u8;
        Color::Rgb(q(self.r), q(self.g), q(self.b))
    }
}

// reason: many independent inputs; kept as a flat parameter list like its callers.
#[allow(clippy::too_many_arguments)]
pub fn blend_tab_pulse_color(
    background: Rgbf,
    glow_color: Rgbf,
    running_color: Rgbf,
    flash_color: Rgbf,
    completion_color: Rgbf,
    glow: f64,
    running: f64,
    flash: f64,
    completion: f64,
) -> Rgbf {
    let mut o = if glow == 0.0 {
        background
    } else {
        Rgbf {
            r: background.r + (glow_color.r - background.r) * glow,
            g: background.g + (glow_color.g - background.g) * glow,
            b: background.b + (glow_color.b - background.b) * glow,
        }
    };
    for (c, k) in [
        (running_color, running),
        (flash_color, flash),
        (completion_color, completion),
    ] {
        if k != 0.0 {
            o.r += (c.r - o.r) * k;
            o.g += (c.g - o.g) * k;
            o.b += (c.b - o.b) * k;
        }
    }
    o
}
