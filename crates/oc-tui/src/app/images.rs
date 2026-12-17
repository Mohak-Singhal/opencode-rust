//! Image previews: `SessionImages` in the transcript (`session.image_preview`), the prompt's attachment previews
//! (`prompt.image_preview`) and `DialogImagePreview` (clicking a preview, or `prompt.images.view`).

use std::collections::HashSet;
use std::sync::Arc;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use serde_json::Value;

use super::{App, Toast};
use crate::graphics::Fit;
use crate::graphics::decode::{Loaded, Source};
use crate::ui::dialog::{Body, Dialog, Size};
use crate::ui::images::{self, ImagePreview, ImageRow, PREVIEW_PURPOSE, Strip};
use crate::ui::text::{Click, put};
use crate::util::locale::{self, width as sw};

/// OpenTUI's default text color, for `<text>` without `fg`.
const DEFAULT_FG: Color = Color::Rgb(255, 255, 255);

mod gallery;
mod pip;
mod preview;
mod seek;
mod strip;
mod video;

/// `<text>` centered in a `width` x `height` box at `(x, top)` (`alignItems`/`justifyContent: center`), truncated.
#[allow(clippy::too_many_arguments)]
fn center_text(
    buf: &mut Buffer,
    text: &str,
    x: u16,
    top: i32,
    width: u16,
    height: u16,
    fg: Color,
    clip: Rect,
) {
    let text = locale::take_width(text, width as usize);
    let tw = sw(&text) as u16;
    let tx = x + (width - tw).div_ceil(2);
    let ty = top + height as i32 / 2;
    if ty < clip.y as i32 || ty >= clip.bottom() as i32 || ty < 0 {
        return;
    }
    let max = clip.right().saturating_sub(tx) as usize;
    if tx >= clip.x {
        put(buf, tx, ty as u16, &text, Style::default().fg(fg), max);
    }
}

/// `deduplicatePromptImages(files).filter(uri starts with data:image/)` with each file's mention text.
pub fn prompt_images(files: &[Value]) -> Vec<(String, Option<String>)> {
    let mut seen: std::collections::HashMap<String, HashSet<String>> =
        std::collections::HashMap::new();
    let dedupe = files.len() >= 2;
    files
        .iter()
        .filter(|f| {
            let uri = f.get("uri").and_then(|u| u.as_str()).unwrap_or("");
            let mention = f
                .get("mention")
                .and_then(|m| m.get("text"))
                .and_then(|t| t.as_str())
                .unwrap_or("");
            if !dedupe || !uri.starts_with("data:image/") || mention.is_empty() {
                return true;
            }
            let meta = serde_json::to_string(&(f.get("name"), f.get("description"), mention))
                .unwrap_or_default();
            seen.entry(meta).or_default().insert(uri.to_string())
        })
        .filter_map(|f| {
            let uri = f.get("uri").and_then(|u| u.as_str())?;
            uri.starts_with("data:image/").then(|| {
                (
                    uri.to_string(),
                    f.get("mention")
                        .and_then(|m| m.get("text"))
                        .and_then(|t| t.as_str())
                        .map(|s| s.to_string()),
                )
            })
        })
        .collect()
}

/// Draw a frame with images: render, finish the images (their escapes go out before the cell diff), then apply
/// the cell diff and the cursor. `write` receives the escapes.
pub fn draw_frame<B: ratatui::backend::Backend>(
    term: &mut ratatui::Terminal<B>,
    app: &mut App,
    write: &mut dyn FnMut(&str),
) -> Result<(), B::Error> {
    term.autoresize()?;
    let mut frame = term.get_frame();
    app.draw(&mut frame);
    let bytes = app.gfx.finish(frame.buffer_mut());
    if !bytes.is_empty() {
        write(&bytes);
    }
    let cursor = app.frame_cursor.map(ratatui::layout::Position::from);
    term.apply_buffer_with_cursor(cursor)?;
    Ok(())
}
