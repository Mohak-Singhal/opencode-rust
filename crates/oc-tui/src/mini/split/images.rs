//! Footer images: graphics layout, the block fallback, emission, and clearing.

use crate::mini::cell::{Buffer, Color, Glyph, Intent};
use std::fmt::Write as _;

/// The images of a snapshot drawn as quadrant characters (`materializeImageFallbacks`).
pub(super) fn blocks_fallback(
    snap: &Buffer,
    images: &[crate::graphics::snapshot::SnapImage],
) -> Buffer {
    let mut out = snap.clone();
    for im in images {
        for cy in 0..im.height {
            for cx in 0..im.width {
                let (x, y) = (im.x + cx, im.y + cy);
                if x >= out.width || y >= out.height {
                    continue;
                }
                let (ch, fg, bg) = crate::graphics::snapshot::block_cell(im, cx, cy);
                let i = y as usize * out.width as usize + x as usize;
                let under = out.cells[i].bg;
                let mix = |c: [u8; 4]| {
                    if c[3] == 255 {
                        Color::rgb(c[0], c[1], c[2])
                    } else {
                        super::super::cell::blend(Color::rgba(c[0], c[1], c[2], c[3]), under)
                    }
                };
                out.cells[i] = super::super::cell::Cell {
                    glyph: Glyph::Text(ch.to_string()),
                    fg: mix(fg),
                    bg: mix(bg),
                    attrs: 0,
                };
            }
        }
    }
    out
}

/// An image box in the footer (`fit: "fit"`), in footer cells.
#[derive(Clone, Debug)]
pub struct FooterImage {
    pub picture: std::sync::Arc<crate::graphics::Picture>,
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

/// A fitted footer image and how it shows.
#[derive(Clone, Debug)]
pub struct Shown {
    handle: u32,
    protocol: crate::graphics::Protocol,
    x: u16,
    y: u16,
    width: u16,
    height: u16,
    pixel_width: u32,
    pixel_height: u32,
    picture: Option<std::sync::Arc<crate::graphics::Picture>>,
}

impl PartialEq for Shown {
    fn eq(&self, o: &Self) -> bool {
        (
            self.handle,
            self.protocol,
            self.x,
            self.y,
            self.width,
            self.height,
            self.pixel_width,
            self.pixel_height,
        ) == (
            o.handle,
            o.protocol,
            o.x,
            o.y,
            o.width,
            o.height,
            o.pixel_width,
            o.pixel_height,
        )
    }
}

/// Images in the footer (the prompt's previews): what the terminal shows and what to send when they change.
#[derive(Default)]
pub struct FooterImages {
    pub salt: u32,
    /// The images the next frame shows.
    pub next: Vec<FooterImage>,
    /// What the terminal shows, with the footer's top line.
    committed: Vec<Shown>,
    committed_top: u32,
}

impl FooterImages {
    /// Fit each box's image (`renderSelf` with `fit: "fit"`) and pick its protocol.
    pub(super) fn layout(&self, caps: &crate::graphics::Caps, term: (u16, u16)) -> Vec<Shown> {
        let mut g = crate::graphics::Graphics::new(caps.clone());
        g.term = term;
        self.next
            .iter()
            .filter_map(|b| {
                let p = &b.picture;
                let (fw, fh) = g.fitted_size(
                    crate::graphics::Fit::Fit,
                    b.width as u32,
                    b.height as u32,
                    p.width,
                    p.height,
                );
                if fw == 0 || fh == 0 {
                    return None;
                }
                let res = caps.resolution.filter(|_| term.0 > 0 && term.1 > 0);
                let px = |cells: u32, total: u16, r: Option<u32>| {
                    r.map(|r| ((cells as f64 * r as f64 / total as f64).round() as u32).max(1))
                        .unwrap_or(0)
                };
                let (pw, ph) = (
                    px(fw, term.0, res.map(|r| r.0)),
                    px(fh, term.1, res.map(|r| r.1)),
                );
                Some(Shown {
                    handle: p.handle,
                    protocol: caps.resolve(crate::graphics::Requested::Auto, (pw, ph)),
                    x: b.x + ((b.width as u32 - fw) / 2) as u16,
                    y: b.y + ((b.height as u32 - fh) / 2) as u16,
                    width: fw as u16,
                    height: fh as u16,
                    pixel_width: pw,
                    pixel_height: ph,
                    picture: Some(p.clone()),
                })
            })
            .collect()
    }

    /// The footer with the images' cells: quadrants for text images, blanks under native ones.
    pub(super) fn apply(&self, footer: &Buffer, shown: &[Shown]) -> Buffer {
        let mut out = footer.clone();
        for s in shown {
            let Some(p) = &s.picture else { continue };
            for cy in 0..s.height {
                for cx in 0..s.width {
                    let (x, y) = (s.x + cx, s.y + cy);
                    if x >= out.width || y >= out.height {
                        continue;
                    }
                    let i = y as usize * out.width as usize + x as usize;
                    out.cells[i] = if s.protocol == crate::graphics::Protocol::Blocks {
                        let src = (0, 0, p.width, p.height);
                        let (ch, fg, bg) =
                            crate::graphics::blocks::quadrant(crate::graphics::blocks::samples(
                                p,
                                src,
                                s.width as u32,
                                s.height as u32,
                                cx as u32,
                                cy as u32,
                            ));
                        let under = out.cells[i].bg;
                        let mix = |c: [u8; 4]| {
                            if c[3] == 255 {
                                Color::rgb(c[0], c[1], c[2])
                            } else {
                                super::super::cell::blend(
                                    Color::rgba(c[0], c[1], c[2], c[3]),
                                    under,
                                )
                            }
                        };
                        super::super::cell::Cell {
                            glyph: Glyph::Text(ch.to_string()),
                            fg: mix(fg),
                            bg: mix(bg),
                            attrs: 0,
                        }
                    } else {
                        let default = Color {
                            r: 0,
                            g: 0,
                            b: 0,
                            a: 255,
                            intent: Intent::Default,
                        };
                        super::super::cell::Cell {
                            glyph: Glyph::Text(" ".into()),
                            fg: default,
                            bg: default,
                            attrs: 0,
                        }
                    };
                }
            }
        }
        out
    }

    /// Send what changed after the footer's rows were painted at line `top`.
    pub(super) fn emit(
        &mut self,
        out: &mut String,
        caps: &crate::graphics::Caps,
        shown: Vec<Shown>,
        top: u32,
        written: &[bool],
    ) {
        use crate::graphics::{Protocol, kitty, resize, sixel};
        let tmux = caps.tmux();
        let moved = top != self.committed_top;
        let kitty_now: Vec<&Shown> = shown
            .iter()
            .filter(|s| s.protocol == Protocol::Kitty)
            .collect();
        let kitty_before: Vec<&Shown> = self
            .committed
            .iter()
            .filter(|s| s.protocol == Protocol::Kitty)
            .collect();
        if moved || kitty_now != kitty_before {
            for (i, _) in self
                .committed
                .iter()
                .enumerate()
                .filter(|(_, s)| s.protocol == Protocol::Kitty)
            {
                kitty::delete(out, self.salt + i as u32 + 1, None, true, tmux);
            }
            for (i, s) in shown
                .iter()
                .enumerate()
                .filter(|(_, s)| s.protocol == Protocol::Kitty)
            {
                let Some(p) = &s.picture else { continue };
                let id = self.salt + i as u32 + 1;
                let pixels = s.pixel_width as u64 * s.pixel_height as u64;
                let downscale = pixels > 0 && p.width as u64 * p.height as u64 >= pixels * 4;
                let (sw, sh) = if downscale {
                    kitty::transmit(
                        out,
                        &resize::area(p, s.pixel_width, s.pixel_height),
                        id,
                        tmux,
                    );
                    (s.pixel_width, s.pixel_height)
                } else {
                    kitty::transmit(out, p, id, tmux);
                    (p.width, p.height)
                };
                let place = kitty::Place {
                    x: s.x as u32,
                    y: top - 1 + s.y as u32,
                    width: s.width as u32,
                    height: s.height as u32,
                    source_x: 0,
                    source_y: 0,
                    source_width: sw,
                    source_height: sh,
                };
                kitty::placement(
                    out,
                    id,
                    i as u32 + 1,
                    place,
                    kitty::placement_z(i as u32 + 1),
                    tmux,
                );
            }
        }
        for s in shown.iter().filter(|s| s.protocol == Protocol::Sixel) {
            let repainted =
                (s.y..s.y + s.height).any(|y| written.get(y as usize).copied().unwrap_or(false));
            if !repainted && !moved && self.committed.contains(s) {
                continue;
            }
            let Some(p) = &s.picture else { continue };
            let resized = ((s.pixel_width, s.pixel_height) != (p.width, p.height))
                .then(|| resize::area(p, s.pixel_width, s.pixel_height));
            if let Some(payload) = sixel::encode(resized.as_ref().unwrap_or(p)) {
                let _ = write!(out, "\x1b[{};{}H", top + s.y as u32, s.x as u32 + 1);
                sixel::framed(out, &payload, tmux);
            }
        }
        self.committed = shown;
        self.committed_top = top;
    }

    /// Free the Kitty images (leaving the screen).
    pub(super) fn clear(&mut self, out: &mut String, caps: &crate::graphics::Caps) {
        for (i, s) in self.committed.iter().enumerate() {
            if s.protocol == crate::graphics::Protocol::Kitty {
                crate::graphics::kitty::delete(
                    out,
                    self.salt + i as u32 + 1,
                    None,
                    true,
                    caps.tmux(),
                );
            }
        }
        self.committed.clear();
    }

    pub(super) fn salt() -> u32 {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0) as u64
            ^ (std::process::id() as u64) << 7;
        1 + (seed % (u32::MAX - crate::graphics::kitty::IMAGE_ID_MASK - 2) as u64 / 2) as u32
    }
}
