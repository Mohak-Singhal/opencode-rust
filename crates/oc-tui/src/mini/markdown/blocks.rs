//! Block quote, horizontal rule and list rendering.

use super::code::{BLANK_END, render_code};
use super::inline::style_chunk;
use super::table::table;
use super::{MdStyle, blit, markdown_code, strip_trailing_newlines};
use crate::mini::cell::{Buffer, Color, Glyph};
use crate::mini::marked::{Kind, ListItem, Token};

pub(super) fn border_color(st: &MdStyle) -> Color {
    st.syntax
        .get("conceal")
        .and_then(|s| s.fg)
        .or(st.syntax.default_style().and_then(|s| s.fg))
        .unwrap_or(st.fg)
}

pub(super) fn blockquote(token: &Token, width: usize, st: &MdStyle) -> Buffer {
    let text = token.text().filter(|t| !t.is_empty()).unwrap_or(" ");
    let inner = markdown_code(
        text,
        width.saturating_sub(2).max(1),
        st,
        Some("markup.quote"),
    );
    let mut buf = Buffer::new(width as u16, inner.height);
    let c = border_color(st);
    for y in 0..inner.height {
        buf.set_blend(
            0,
            y as i32,
            Glyph::Text("│".into()),
            c,
            Color::TRANSPARENT,
            0,
        );
    }
    blit(&mut buf, &inner, 2, 0);
    buf
}

pub(super) fn hr(width: usize, st: &MdStyle) -> Buffer {
    let c = st.syntax.get("conceal").and_then(|s| s.fg).unwrap_or(st.fg);
    let mut buf = Buffer::new(width as u16, 1);
    for x in 0..width {
        buf.set_blend(
            x as i32,
            0,
            Glyph::Text("─".into()),
            c,
            Color::TRANSPARENT,
            0,
        );
    }
    buf
}

pub(super) fn list(token: &Token, width: usize, st: &MdStyle) -> Buffer {
    let Kind::List {
        ordered,
        start,
        items,
        ..
    } = &token.kind
    else {
        return Buffer::new(width as u16, 1);
    };
    let start = start.unwrap_or(1);
    let marker_width = items
        .iter()
        .enumerate()
        .map(|(i, _)| {
            if *ordered {
                format!("{}.", start + i as u64).len()
            } else {
                1
            }
        })
        .max()
        .unwrap_or(1)
        .max(1);
    let mut rows: Vec<(Buffer, usize)> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let marker = if *ordered {
            format!("{}.", start + i as u64)
        } else {
            "-".to_string()
        };
        let content_w = width.saturating_sub(marker_width + 1).max(1);
        let content = list_item_content(item, content_w, st);
        let h = content.height.max(1);
        let mut row = Buffer::new(width as u16, h);
        let m = style_chunk(
            &format!("{:>w$} ", marker, w = marker_width),
            "markup.list",
            st,
        );
        row.draw_chunks(0, 0, &[m], marker_width + 1);
        blit(&mut row, &content, (marker_width + 1) as i32, 0);
        let margin_bottom = usize::from(BLANK_END.is_match(&item.raw));
        rows.push((row, margin_bottom));
    }
    let total: usize = rows.iter().map(|(b, m)| b.height as usize + m).sum();
    let mut buf = Buffer::new(width as u16, total.max(1) as u16);
    let mut y = 0;
    for (row, mb) in rows {
        blit(&mut buf, &row, 0, y as i32);
        y += row.height as usize + mb;
    }
    buf
}

fn list_item_content(item: &ListItem, width: usize, st: &MdStyle) -> Buffer {
    let mut children: Vec<(Buffer, usize)> = Vec::new();
    let mut pending = 0;
    for t in &item.tokens {
        match t.kind {
            Kind::Checkbox { .. } => continue,
            Kind::Space => {
                pending = pending.max(1);
                continue;
            }
            _ => {}
        }
        let b = match &t.kind {
            Kind::Text { .. } | Kind::Paragraph { .. } => {
                markdown_code(strip_trailing_newlines(&t.raw), width, st, None)
            }
            Kind::List { .. } => list(t, width, st),
            Kind::Code { lang, text } => render_code(text, lang.as_deref(), width, st, false, None),
            Kind::Blockquote { .. } => blockquote(t, width, st),
            Kind::Hr => hr(width, st),
            Kind::Table { header, rows, .. } => table(header, rows, width, st),
            _ if !t.raw.is_empty() => markdown_code(&t.raw, width, st, None),
            _ => continue,
        };
        let margin = if matches!(t.kind, Kind::List { .. }) {
            0
        } else {
            pending
        };
        pending = 0;
        children.push((b, margin));
    }
    let total: usize = children.iter().map(|(b, m)| b.height as usize + m).sum();
    let mut buf = Buffer::new(width as u16, total.max(1) as u16);
    let mut y = 0;
    for (b, m) in children {
        y += m;
        blit(&mut buf, &b, 0, y as i32);
        y += b.height as usize;
    }
    buf
}
