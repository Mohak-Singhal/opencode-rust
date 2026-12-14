//! Static entry rendering: text rows, compaction rule, turn summary, image size and tail column math.

use super::Commit;
use super::grouping::{entry_color, entry_look, syntax_of};
use crate::mini::cell::{Buffer, Color, Glyph, StyledChunk};
use crate::mini::markdown::{self, MdStyle, blit};
use crate::mini::structured;
use crate::mini::text::{WrapMode, layout_first};
use crate::mini::theme::RunTheme;
use crate::mini::tool::EntryBody;
use crate::mini::types::*;

pub(super) fn text_rows(content: &str, fg: Color, attrs: u8, width: usize, first: usize) -> Buffer {
    let chunks = vec![StyledChunk {
        text: content.to_string(),
        fg,
        bg: Color::TRANSPARENT,
        attrs,
    }];
    let lines = layout_first(&chunks, width, WrapMode::Word, first);
    let mut buf = Buffer::new(width as u16, lines.len().max(1) as u16);
    for (i, l) in lines.iter().enumerate() {
        buf.draw_chunks(0, i as i32, &l.chunks, width);
    }
    buf
}

/// `staticBody(commit, body, spaced)`.
pub(super) fn static_body(commit: &StreamCommit, body: EntryBody, spaced: usize) -> EntryBody {
    if spaced == 0 {
        return body;
    }
    let EntryBody::Text(t) = &body else {
        return body;
    };
    if commit.kind != EntryKind::Tool
        || commit.phase != Phase::Progress
        || commit.tool_state != Some(ToolStateKind::Completed)
    {
        return body;
    }
    match t.strip_prefix('\n') {
        Some(rest) => EntryBody::Text(rest.to_string()),
        None => body,
    }
}

/// The fitted size of a scrollback image (`writeImage`'s `getFittedSize`): at most the terminal width and the
/// rows above the footer and caption, and (with a known pixel size) no more cells than the image has pixels.
#[allow(clippy::too_many_arguments)]
pub fn scrollback_image_size(
    caps: &crate::graphics::Caps,
    term: (u16, u16),
    footer: usize,
    width: usize,
    caption: usize,
    image_w: u32,
    image_h: u32,
) -> (u32, u32) {
    let res = caps.resolution.filter(|_| term.0 > 0 && term.1 > 0);
    let target_w = match res {
        Some((rw, _)) => {
            (width as u64).min(((image_w as u64 * term.0 as u64) / rw.max(1) as u64).max(1))
        }
        None => width as u64,
    };
    let rows = (term.1 as i64 - footer as i64 - caption as i64).max(0) as u64;
    let target_h = match res {
        Some((_, rh)) => rows.min(((image_h as u64 * term.1 as u64) / rh.max(1) as u64).max(1)),
        None => rows,
    };
    let mut g = crate::graphics::Graphics::new(caps.clone());
    g.term = term;
    g.fitted_size(
        crate::graphics::Fit::Fit,
        target_w as u32,
        target_h as u32,
        image_w,
        image_h,
    )
}

/// `RunEntryContent`: render one entry body at `width`.
pub fn render_entry(
    commit: &StreamCommit,
    body: &EntryBody,
    theme: &RunTheme,
    width: usize,
    first: usize,
    mono: bool,
    suppress_backgrounds: bool,
) -> Buffer {
    let syntax = syntax_of(theme);
    if commit.compaction {
        return compaction_rule(&commit.text, theme, width);
    }
    match body {
        EntryBody::None => Buffer::new(width as u16, 1),
        EntryBody::Text(t) => {
            let (fg, attrs) = entry_look(commit, &theme.entry);
            text_rows(t, fg, attrs, width, first)
        }
        EntryBody::Code { content, filetype } => {
            let st = MdStyle {
                syntax: &syntax,
                fg: entry_color(commit, theme),
                mono,
            };
            let buf = markdown::code_block(content, filetype.as_deref(), width, &st, false);
            if filetype.is_some() {
                // `drawUnstyledText={false}`: a synchronous snapshot is taken before highlighting
                // finishes, so the rows stay blank.
                Buffer::new(buf.width, buf.height)
            } else {
                buf
            }
        }
        EntryBody::Markdown(t) => {
            let st = MdStyle {
                syntax: &syntax,
                fg: entry_color(commit, theme),
                mono,
            };
            let streaming = commit.phase == Phase::Progress;
            let (_, r) = markdown::render(t, None, streaming, width, &st);
            r.compose(width as u16)
        }
        EntryBody::Structured(snap) => {
            structured::render(snap, theme, &syntax, width, mono, suppress_backgrounds)
        }
    }
}

/// The compaction rule: `──── Compaction ────`.
fn compaction_rule(text: &str, theme: &RunTheme, width: usize) -> Buffer {
    let mut buf = Buffer::new(width as u16, 1);
    let label = crate::mini::cell::str_width(text) + 2;
    let rest = width.saturating_sub(label);
    let left = rest / 2 + rest % 2;
    let right = rest / 2;
    let c = theme.block.muted;
    for x in 0..left {
        buf.set_blend(
            x as i32,
            0,
            Glyph::Text("─".into()),
            c,
            Color::TRANSPARENT,
            0,
        );
    }
    buf.draw_chunks(
        (left + 1) as i32,
        0,
        &[StyledChunk::plain(text, c)],
        width.saturating_sub(left + 1),
    );
    for x in 0..right {
        buf.set_blend(
            (left + label + x) as i32,
            0,
            Glyph::Text("─".into()),
            c,
            Color::TRANSPARENT,
            0,
        );
    }
    buf
}

/// `turnSummaryWriter`: `Agent · model · duration` (truncated, no wrap).
pub fn turn_summary(
    width: usize,
    agent: &str,
    model: &str,
    duration: &str,
    theme: &RunTheme,
    mono: bool,
) -> Commit {
    let dot = if mono { "-" } else { "·" };
    let chunks = vec![
        StyledChunk::plain(agent, theme.block.text),
        StyledChunk::plain(
            format!(" {dot} {model} {dot} {duration}"),
            theme.block.muted,
        ),
    ];
    let lines = crate::mini::text::layout(&chunks, width.max(1), WrapMode::None, true);
    let mut buf = Buffer::new(width.max(1) as u16, 1);
    if let Some(l) = lines.first() {
        buf.draw_chunks(0, 0, &l.chunks, width);
    }
    Commit {
        buf,
        row_columns: width.max(1),
        start_on_new_line: true,
        trailing_newline: false,
        images: vec![],
    }
}

/// Blit helper re-export for writers.
pub fn place(dst: &mut Buffer, src: &Buffer, x: i32, y: i32) {
    blit(dst, src, x, y);
}

/// `snapshotRowWidths`: columns of each row up to `row_columns`, without trailing empty cells.
pub fn row_widths(buf: &Buffer, row_columns: usize) -> Vec<usize> {
    (0..buf.height)
        .map(|y| {
            let mut x = row_columns.min(buf.width as usize);
            while x > 0 && buf.get(x as u16 - 1, y).glyph == Glyph::Empty {
                x -= 1;
            }
            x
        })
        .collect()
}

/// `advanceSplitTailColumn`.
fn advance_tail(mut tail: usize, columns: usize, width: usize) -> usize {
    let mut remaining = columns;
    while remaining > 0 {
        if tail >= width {
            tail = 0;
        }
        let step = remaining.min(width - tail);
        tail += step;
        remaining -= step;
        if remaining > 0 && tail >= width {
            tail = 0;
        }
    }
    tail
}

/// `getSplitTailColumnAfterCommit`: the output column after `commit` is appended at `tail`.
pub fn tail_after_commit(commit: &Commit, tail: usize, width: usize) -> usize {
    let mut tail = if commit.start_on_new_line && tail > 0 {
        0
    } else {
        tail
    };
    let widths = row_widths(&commit.buf, commit.row_columns);
    for (i, w) in widths.iter().enumerate() {
        tail = advance_tail(tail, *w, width.max(1));
        if i + 1 < widths.len() || commit.trailing_newline {
            tail = 0;
        }
    }
    tail
}
