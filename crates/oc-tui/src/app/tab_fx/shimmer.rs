//! The title shimmer of a tab: the light band while the title is generated and the wipe-in of the new one.

use crate::app::App;
use crate::theme::Rgba;
use ratatui::buffer::Buffer;

const SHIMMER_DURATION: f64 = 1200.0;
const SHIMMER_FADE: f64 = 240.0;
const ARRIVAL_DURATION: f64 = 450.0;
const WIPE_FEATHER: f64 = 4.0;

/// `TitleShimmerRenderable` (`component/title-shimmer.tsx`): while a tab's title is being generated, a light band
/// sweeps its characters (they fade toward the backdrop away from the band); the new title then wipes in over the
/// old one (450 ms, 4-cell feather).
#[derive(Clone, Debug, Default)]
pub struct TitleShimmer {
    rename: Option<(String, bool)>,
    pending_title: Option<String>,
    enabled: bool,
    elapsed: f64,
    blend: f64,
    fresh: bool,
    live: bool,
    arrival: Option<f64>,
    /// The last painted title cells (symbol, fg, modifiers), the wipe's old side.
    previous: Option<Vec<(String, ratatui::style::Color, ratatui::style::Modifier)>>,
}

impl TitleShimmer {
    fn new() -> TitleShimmer {
        TitleShimmer {
            enabled: true,
            fresh: true,
            ..Default::default()
        }
    }

    fn shimmering(&self) -> bool {
        self.rename
            .as_ref()
            .is_some_and(|(title, pending)| *pending && Some(title) == self.pending_title.as_ref())
    }

    pub fn animating(&self) -> bool {
        self.enabled && (self.shimmering() || self.arrival.is_some() || self.blend > 0.0)
    }

    fn changed(&mut self) {
        if !self.live && self.animating() {
            self.fresh = true;
        }
        self.live = self.animating();
        if !self.animating() {
            self.previous = None;
        }
    }

    /// The `rename` and `enabled` props.
    fn set(&mut self, title: &str, pending: bool, enabled: bool) {
        if enabled != self.enabled {
            self.enabled = enabled;
            if !enabled {
                self.arrival = None;
                self.blend = 0.0;
            }
            self.changed();
        }
        let current = self.rename.clone();
        if current
            .as_ref()
            .is_some_and(|(t, p)| t == title && *p == pending)
        {
            return;
        }
        let was_pending = current.as_ref().is_some_and(|(_, p)| *p);
        if pending && !was_pending {
            if self.pending_title.as_deref() != Some(title) {
                self.blend = 0.0;
            }
            self.pending_title = Some(title.to_string());
            if self.blend == 0.0 {
                self.elapsed = 0.0;
            }
            self.arrival = None;
            self.previous = None;
        }
        // Only an automatic rename replaces the last painted title with a wipe.
        if current.as_ref().map(|(t, _)| t.as_str()) != Some(title) {
            self.arrival = (was_pending && self.enabled && self.previous.is_some()).then_some(0.0);
            if self.arrival.is_none() {
                self.blend = 0.0;
            }
        }
        self.rename = Some((title.to_string(), pending));
        self.changed();
    }

    /// `renderSelf` over the title already drawn at (`x`, `y`), `width` cells: advance by `delta` and shade.
    fn render(
        &mut self,
        buf: &mut Buffer,
        x: u16,
        y: u16,
        width: usize,
        backdrop: Rgba,
        delta: f64,
    ) {
        if !self.animating() || width == 0 || y >= buf.area.bottom() {
            return;
        }
        let delta = if self.fresh { 0.0 } else { delta };
        self.fresh = false;
        self.elapsed = (self.elapsed + delta) % SHIMMER_DURATION;
        if let Some(a) = self.arrival {
            let a = a + delta;
            self.arrival = Some(a);
            if a >= ARRIVAL_DURATION {
                self.arrival = None;
                self.blend = 0.0;
            }
        }
        let towards = if self.shimmering() || self.arrival.is_some() {
            delta
        } else {
            -delta
        };
        self.blend = (self.blend + towards / SHIMMER_FADE).clamp(0.0, 1.0);
        self.live = self.animating();
        if !self.animating() {
            self.previous = None;
            return;
        }
        let width = width.min(buf.area.right().saturating_sub(x) as usize);
        let cells: Vec<(String, ratatui::style::Color, ratatui::style::Modifier)> = (0..width)
            .map(|i| {
                let c = &buf[(x + i as u16, y)];
                (c.symbol().to_string(), c.fg, c.modifier)
            })
            .collect();
        let end = cells
            .iter()
            .rposition(|(s, _, _)| !(s == " " || s.is_empty()))
            .map(|p| p + 1)
            .unwrap_or(0);
        let wipe_front = match (&self.arrival, &self.previous) {
            (Some(a), Some(prev)) => Some(
                -WIPE_FEATHER
                    + crate::ui::tab_pulse::coast(a / ARRIVAL_DURATION)
                        * (end.max(prev.len()) as f64 + WIPE_FEATHER * 2.0),
            ),
            _ => None,
        };
        let cut = wipe_front
            .map(|f| f.round().clamp(0.0, width as f64) as usize)
            .unwrap_or(0);
        if let (Some(_), Some(prev)) = (wipe_front, &self.previous) {
            for col in cut..width {
                let cell = &mut buf[(x + col as u16, y)];
                match prev.get(col) {
                    Some((s, f, m)) => {
                        cell.set_symbol(s);
                        cell.set_fg(*f);
                        cell.modifier = *m;
                    }
                    None => {
                        cell.set_symbol(" ");
                    }
                }
            }
        }
        if wipe_front.is_none() {
            self.previous = Some(cells[..end.max(1).min(cells.len())].to_vec());
        }
        let span = self.previous.as_ref().map(|p| p.len()).unwrap_or(end) as f64;
        let front = -4.0
            + crate::ui::tab_pulse::coast(self.elapsed / SHIMMER_DURATION) * (span + 4.0 + 18.0);
        let level = crate::ui::tab_pulse::smootherstep(self.blend);
        let b = crate::ui::tab_pulse::Rgbf::of(backdrop);
        for col in 0..width {
            let old = wipe_front.is_none() || col >= cut;
            let mut visibility = if old {
                1.0 - 0.6
                    * level
                    * (1.0 - crate::ui::tab_pulse::intensity_at(col as f64, front, 4.0, 18.0))
            } else {
                1.0
            };
            if let Some(w) = wipe_front {
                let distance = if old {
                    col as f64 - w
                } else {
                    w - (col as f64 + 1.0)
                };
                visibility *=
                    crate::ui::tab_pulse::smootherstep((distance / WIPE_FEATHER).clamp(0.0, 1.0));
            }
            let strength = 1.0 - visibility;
            let cell = &mut buf[(x + col as u16, y)];
            if let ratatui::style::Color::Rgb(r, g, bl) = cell.fg {
                let mix = |c: u8, t: f64| c as f64 / 255.0 + (t - c as f64 / 255.0) * strength;
                cell.set_fg(
                    crate::ui::tab_pulse::Rgbf {
                        r: mix(r, b.r),
                        g: mix(g, b.g),
                        b: mix(bl, b.b),
                    }
                    .color(),
                );
            }
        }
    }
}

impl App {
    /// The title shimmer of a tab (`rail` or strip), after its title was drawn.
    #[allow(clippy::too_many_arguments)]
    pub fn tab_title_shimmer(
        &mut self,
        buf: &mut Buffer,
        rail: bool,
        id: &str,
        x: u16,
        y: u16,
        width: usize,
        backdrop: Rgba,
        delta: f64,
    ) {
        let title = self
            .store
            .session(id)
            .and_then(|s| s.title.clone())
            .unwrap_or_default();
        let pending = self.title_generating.contains(id);
        let enabled = self.config.animations();
        let map = if rail {
            &mut self.rail_shimmer
        } else {
            &mut self.strip_shimmer
        };
        let fresh = !map.contains_key(id);
        let s = map.entry(id.to_string()).or_insert_with(TitleShimmer::new);
        s.set(&title, pending, enabled);
        s.render(buf, x, y, width, backdrop, if fresh { 0.0 } else { delta });
    }
}
