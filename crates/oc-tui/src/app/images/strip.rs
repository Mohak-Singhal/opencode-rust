use super::*;

impl App {
    /// Rows of a transcript image strip, 0 while `session.image_preview` is off.
    pub fn session_image_height(&self) -> u16 {
        if self.config.bool("session.image_preview") == Some(true) {
            images::preview_height(self.size.1)
        } else {
            0
        }
    }

    /// The prompt's preview strip rows (`prompt.image_preview`), `inner` columns wide.
    pub(in crate::app) fn prompt_strip(&self, inner: u16) -> Option<Arc<Strip>> {
        if self.config.bool("prompt.image_preview") != Some(true) {
            return None;
        }
        let media = self.prompt_media();
        if media.is_empty() {
            return None;
        }
        let imgs: Vec<(String, Option<String>)> = media
            .iter()
            .map(|(uri, mention, _)| (uri.clone(), mention.clone()))
            .collect();
        let height = images::preview_height(self.size.1);
        let mut s = images::strip(
            imgs.iter().map(|(u, _)| u.clone()).collect(),
            height,
            inner,
            true,
        );
        s.mentions = imgs.into_iter().map(|(_, m)| m).collect();
        s.videos = media.iter().map(|(_, _, video)| *video).collect();
        Some(Arc::new(s))
    }

    /// Draw the strips whose rows are at `rows` (`(row index from area.y, row)`), clipped to `clip`.
    pub(in crate::app) fn draw_strip_rows(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        rows: &[(usize, ImageRow)],
        clip: Rect,
    ) {
        let near: Vec<String> = rows
            .iter()
            .flat_map(|(_, r)| {
                r.strip
                    .uris
                    .iter()
                    .zip(r.strip.videos.iter())
                    .filter(|(_, is_video)| **is_video)
                    .map(|(uri, _)| uri.clone())
                    .collect::<Vec<_>>()
            })
            .collect();
        self.stills.keep(&near);
        self.stills.forget_far(&near);
        let mut seen: HashSet<usize> = HashSet::new();
        for (i, r) in rows {
            if !seen.insert(Arc::as_ptr(&r.strip) as usize) {
                continue;
            }
            let top = area.y as i32 + *i as i32 - r.row as i32;
            self.draw_image_strip(buf, area.x, top, &r.strip, clip);
        }
    }

    fn draw_image_strip(&mut self, buf: &mut Buffer, x0: u16, top: i32, strip: &Strip, clip: Rect) {
        let h = strip.height as u32;
        // The prompt's texts are muted; the transcript's have no color of their own.
        let text_fg = if strip.more_opens {
            self.theme().text.muted.tui()
        } else {
            DEFAULT_FG
        };
        for (j, &(bx, bw)) in strip.boxes.iter().enumerate() {
            let Some(uri) = strip.uris.get(j) else {
                continue;
            };
            let bx = x0 + bx;
            if strip.videos.get(j).copied().unwrap_or(false) {
                self.draw_inline_video(buf, uri, bx, top, bw, h, clip, text_fg);
            } else {
                match self.images.get(uri) {
                    Loaded::Ready(p) => {
                        self.gfx
                            .draw_at(buf, &p, bx as i32, top, bw as u32, h, Fit::Cover, clip)
                    }
                    Loaded::Failed => {
                        center_text(buf, "No preview", bx, top, bw, strip.height, text_fg, clip)
                    }
                    Loaded::Pending => {}
                }
            }
            self.image_box_hit(Rect::new(bx, top.max(0) as u16, bw, 0), top, strip, j, clip);
        }
        if let Some((mx, mw, label)) = &strip.more {
            let mx = x0 + mx;
            center_text(buf, label, mx, top, *mw, strip.height, text_fg, clip);
            if strip.more_opens {
                self.image_box_hit(
                    Rect::new(mx, 0, *mw, 0),
                    top,
                    strip,
                    strip.boxes.len(),
                    clip,
                );
            }
        }
    }

    // reason: each parameter is an independent input; a parameter struct would only rename them.
    /// A click on the box opens the preview at `index`; it wins over the row's own click.
    fn image_box_hit(&mut self, r: Rect, top: i32, strip: &Strip, index: usize, clip: Rect) {
        let y0 = top.max(clip.y as i32);
        let y1 = (top + strip.height as i32).min(clip.bottom() as i32);
        if y1 <= y0 {
            return;
        }
        let rect = Rect::new(r.x, y0 as u16, r.width, (y1 - y0) as u16).intersection(clip);
        if rect.is_empty() {
            return;
        }
        self.hits.insert(
            0,
            (
                rect,
                Click::Custom(format!("{}{}", images::CLICK, self.image_hits.len())),
            ),
        );
        self.image_hits.push((
            strip.uris.clone(),
            strip.mentions.clone(),
            index,
            strip.videos.get(index).copied().unwrap_or(false),
        ));
    }
}
