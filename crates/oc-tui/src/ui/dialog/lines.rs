//! Line builders for dialog bodies: images, text, headers, and select lists.

use super::bodies::{TextDialog, button_row};
use super::footer::{footer_band, footer_lines};
use super::select::{Item, Select};
use super::{DIALOG_INSET, DIALOG_LIST_INSET, Size, select_content_width};
use crate::keymap::Keybinds;
use crate::theme::resolve::Theme;
use crate::ui::text::{Click, SLine, Seg, Wrap, bold, clip, fg, fg_bg, seg, wrap};
use crate::util::locale;
use crate::util::locale::width as sw;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

/// `DialogImagePreview` in the legacy layout: the header, blank rows for the image, then `← previous`, the label
/// and `next →` spread across the row (`justifyContent: space-between`).
pub(super) fn image_lines(
    p: &super::super::images::ImagePreview,
    w: usize,
    area: Rect,
    t: &Theme,
    new_designs: bool,
) -> Vec<SLine> {
    let inner = w.saturating_sub(DIALOG_INSET * 2);
    let mut v = vec![
        header(
            &format!("Image {} of {}", p.index + 1, p.uris.len()),
            "esc",
            t,
            w,
            new_designs,
        ),
        SLine::blank(),
    ];
    for _ in 0..super::super::images::preview_image_rows(area.height) {
        v.push(SLine::blank());
    }
    v.push(SLine::blank());
    let many = p.uris.len() > 1;
    let prev = if many { "← previous" } else { "" };
    let next = if many { "next →" } else { "" };
    let label_c = if p.failed {
        t.text.feedback.error.base
    } else {
        t.text.muted
    };
    let label = locale::take_width(&p.label(), inner.saturating_sub(sw(prev) + sw(next)));
    let free = inner.saturating_sub(sw(prev) + sw(&label) + sw(next));
    let left_gap = free.div_ceil(2);
    let right_gap = free - left_gap;
    v.push(SLine::new(vec![
        pad(DIALOG_INSET),
        seg(prev, fg(t.text.muted)).on_click(Click::Custom("act:prev".into())),
        pad(left_gap),
        seg(label, fg(label_c)),
        pad(right_gap),
        seg(next, fg(t.text.muted)).on_click(Click::Custom("act:next".into())),
    ]));
    v.push(SLine::blank());
    v
}

pub(super) fn media_lines(
    v: &crate::app::media::MediaViewer,
    w: usize,
    t: &Theme,
    new_designs: bool,
) -> Vec<SLine> {
    let current = v.items.get(v.index);
    let title = if v.scanning {
        format!("Media {} of {}…", v.index.saturating_add(1), v.items.len())
    } else {
        format!("Media {} of {}", v.index.saturating_add(1), v.items.len())
    };
    let mut lines = vec![header(&title, "esc", t, w, new_designs), SLine::blank()];
    lines.push(SLine::new(vec![
        pad(DIALOG_INSET),
        Seg::new(
            current
                .and_then(|i| i.name.as_deref())
                .unwrap_or("Unnamed media"),
            bold(fg(t.text.base)),
        ),
    ]));
    lines.push(SLine::new(vec![
        pad(DIALOG_INSET),
        seg(
            match current.map(|i| i.kind) {
                Some(crate::app::media::MediaKind::Video) => "Video",
                Some(crate::app::media::MediaKind::Image) => "Image",
                None => "No media",
            },
            fg(t.text.muted),
        ),
    ]));
    lines.push(SLine::blank());
    let position = format!(
        "{:02}:{:02}",
        v.position_ms / 60000,
        v.position_ms / 1000 % 60
    );
    let duration = v
        .duration_ms
        .map(|ms| format!("{:02}:{:02}", ms / 60000, ms / 1000 % 60))
        .unwrap_or_else(|| "--:--".into());
    // Seek bar row (upstream `SeekBar` paint): elapsed, bar, total. Computed before the
    // status line consumes `position`/`duration`.
    let seek_line = (current.is_some_and(|i| i.kind == crate::app::media::MediaKind::Video)
        && v.duration_ms.is_some_and(|d| d > 0))
    .then(|| {
        let dur_s = v.duration_ms.unwrap() as f64 / 1000.0;
        let elapsed = crate::app::media::format_duration(v.position_ms as f64 / 1000.0);
        let total = crate::app::media::format_duration(dur_s);
        crate::app::media::seek_bar_layout(w, &elapsed, &total).map(|(_, bar_w)| {
            let head = crate::app::media::seek_head(v.position_ms as f64 / 1000.0, bar_w, dur_s);
            let ff = t.text.formfield;
            let marker = if v.seek_scrubbing { None } else { v.seek_hover };
            let mut bar_segs: Vec<Seg> = Vec::new();
            let segments = [
                ("━", ff.selected, 0, head),
                (
                    "●",
                    if v.seek_scrubbing {
                        ff.pressed
                    } else {
                        ff.focused
                    },
                    head,
                    head + 1,
                ),
                ("─", t.text.muted, head + 1, bar_w),
            ];
            for (cell, color, from, to) in segments {
                let (from, to) = (from.min(bar_w), to.min(bar_w));
                let run = |from: u16, to: u16| {
                    Seg::new(
                        cell.repeat(usize::from(to.saturating_sub(from))),
                        Style::default().fg(color.tui()),
                    )
                };
                match marker.filter(|m| *m != head && *m >= from && *m < to) {
                    Some(m) => {
                        let before = run(from, m);
                        if !before.text.is_empty() {
                            bar_segs.push(before);
                        }
                        bar_segs.push(Seg::new("│", Style::default().fg(ff.hovered.tui())));
                        let after = run(m + 1, to);
                        if !after.text.is_empty() {
                            bar_segs.push(after);
                        }
                    }
                    None => {
                        let r = run(from, to);
                        if !r.text.is_empty() {
                            bar_segs.push(r);
                        }
                    }
                }
            }
            let mut segs = vec![
                pad(DIALOG_INSET),
                seg(elapsed, fg(t.text.muted)),
                seg(" ".to_string(), fg(t.text.muted)),
            ];
            segs.extend(bar_segs);
            segs.push(seg(" ".to_string(), fg(t.text.muted)));
            segs.push(seg(total, fg(t.text.muted)));
            SLine::new(segs)
        })
    })
    .flatten();
    lines.push(SLine::new(vec![
        pad(DIALOG_INSET),
        seg(
            format!(
                "{}  {}  {} / {}  volume {}%{}{}  zoom {}x  {:?}",
                if v.playing {
                    "▶ playing"
                } else {
                    "▮▮ paused"
                },
                if v.pip { "PiP on" } else { "PiP off" },
                position,
                duration,
                v.volume,
                if v.muted { " muted" } else { "" },
                if v.looping { " loop" } else { "" },
                v.zoom,
                v.view_mode
            ),
            fg(t.text.muted),
        ),
    ]));
    if let Some(seek) = seek_line {
        lines.push(seek);
    }
    if v.show_info
        && let Some(item) = current
    {
        lines.push(SLine::new(vec![
            pad(DIALOG_INSET),
            seg(
                format!(
                    "{} · {} · {}",
                    item.mime,
                    item.name.as_deref().unwrap_or("Unnamed"),
                    item.uri
                ),
                fg(t.text.muted),
            ),
        ]));
    }
    if v.show_keys {
        lines.push(SLine::new(vec![
            pad(DIALOG_INSET),
            seg("Keys: ←/→ items, ⇧←/→ pan/seek, ↑/↓ pan/volume, [/] media, ,/. frame, 0–9 jump, m mute, l loop, p PiP, +/- zoom, f view, r reset, i details, c copy, ? keys", fg(t.text.muted)),
        ]));
    }
    lines.push(SLine::new(vec![
        pad(DIALOG_INSET),
        seg(
            "←/→ items · ⇧←/→ pan/seek · [/] navigate · space play · ,/. frame · m mute · l loop · f fit/fill/actual · p PiP",
            fg(t.text.muted),
        ),
    ]));
    lines.push(SLine::blank());
    lines
}

pub(super) fn text_lines(
    td: &mut TextDialog,
    w: usize,
    area: Rect,
    narrow: bool,
    t: &Theme,
    new_designs: bool,
) -> Vec<SLine> {
    if td.empty {
        return Vec::new();
    }
    let ins = td.inset.unwrap_or(DIALOG_INSET);
    let inner = w.saturating_sub(ins * 2);
    let mut v = vec![text_header(td, t, w, new_designs)];
    for l in &td.under_header {
        v.push(l.clone().prefixed(&[pad(ins)]));
    }
    v.push(SLine::blank());
    for l in &td.pre {
        v.push(l.clone().prefixed(&[pad(ins)]));
    }
    let max = td
        .height
        .unwrap_or_else(|| (area.height as usize).saturating_sub(10).max(3));
    let total = td.lines.len();
    td.scroll = td.scroll.min(total.saturating_sub(max));
    let shown: Vec<SLine> = td.lines.iter().skip(td.scroll).take(max).cloned().collect();
    match td.band {
        Some(band) => {
            let row = |l: SLine| l.prefixed(&[pad(ins)]).with_bg(Some(band.tui()));
            if !td.band_scrolls {
                v.push(SLine::blank().with_bg(Some(band.tui())));
            }
            for l in shown {
                v.push(row(l));
            }
            if !td.band_scrolls {
                v.push(SLine::blank().with_bg(Some(band.tui())));
            }
        }
        None => {
            for l in shown {
                v.push(l.prefixed(&[pad(ins)]));
            }
            if let Some(h) = td.height {
                for _ in total.saturating_sub(td.scroll).min(h)..h {
                    v.push(SLine::blank());
                }
            }
        }
    }
    if !td.post.is_empty() {
        v.push(SLine::blank());
        for l in &td.post {
            v.push(l.clone().prefixed(&[pad(ins)]));
        }
    }
    if let Some(b) = &td.buttons {
        v.push(SLine::blank());
        v.push(button_row(&b.labels, b.active, ins, inner, t));
    } else if let Some(label) = &td.button {
        v.push(SLine::blank());
        let text = format!("   {label}   ");
        let bw = sw(&text);
        v.push(
            SLine::new(vec![
                pad(ins + inner.saturating_sub(bw)),
                Seg::new(
                    text,
                    fg_bg(
                        t.text.action.primary.focused,
                        t.background.action.primary.focused,
                    ),
                ),
            ])
            .on_click(Some(Click::Custom("ok".into()))),
        );
    } else if let Some(f) = td.footer.as_ref().filter(|f| !f.is_empty()) {
        v.push(SLine::blank());
        if new_designs {
            v.extend(footer_band(f, inner, ins, narrow, t));
        } else {
            v.extend(
                footer_lines(f, inner, narrow, t, false)
                    .into_iter()
                    .map(|l| l.prefixed(&[pad(ins)])),
            );
        }
    } else if td.empty_footer_gap {
        v.push(SLine::blank());
    }
    v.push(SLine::blank());
    v
}

pub(super) fn pad(n: usize) -> Seg {
    Seg::new(" ".repeat(n), Style::default())
}

/// `DialogHeader` at `DIALOG_INSET`: bold title, `esc` (or another close label) at the right.
pub(super) fn header(title: &str, right: &str, t: &Theme, w: usize, new_designs: bool) -> SLine {
    header_at(title, right, t, w, DIALOG_INSET, new_designs)
}

fn header_at(
    title: &str,
    right: &str,
    t: &Theme,
    w: usize,
    inset: usize,
    new_designs: bool,
) -> SLine {
    let avail = w.saturating_sub(inset * 2 + sw(right));
    let title = locale::take_width(title, avail);
    let gap = w.saturating_sub(inset * 2 + sw(&title) + sw(right));
    let title_style = if new_designs {
        fg(t.text.base)
    } else {
        bold(fg(t.text.base))
    };
    SLine::new(vec![
        pad(inset),
        Seg::new(title, title_style),
        pad(gap),
        seg(right, fg(t.text.muted)),
    ])
    .on_click(Some(Click::Custom("esc".into())))
}

fn text_header(td: &TextDialog, t: &Theme, w: usize, new_designs: bool) -> SLine {
    let ins = td.inset.unwrap_or(DIALOG_INSET);
    if let Some(view) = &td.title_view {
        let close = td.close_label.as_str();
        let avail = w.saturating_sub(ins * 2 + sw(close));
        let title = clip(view, avail);
        let used: usize = title.iter().map(|s| s.width()).sum();
        let mut segs = vec![pad(ins)];
        segs.extend(title);
        segs.push(pad(w.saturating_sub(ins * 2 + used + sw(close))));
        segs.push(seg(close, fg(t.text.muted)));
        return SLine::new(segs).on_click(Some(Click::Custom("esc".into())));
    }
    let Some((extra, grows)) = &td.title_extra else {
        return header_at(&td.title, &td.close_label, t, w, ins, new_designs);
    };
    let inner = w.saturating_sub(ins * 2);
    let gap = td.header_gap.max(1);
    let close = td.close_label.as_str();
    let tw = sw(&td.title);
    let title_style = if new_designs {
        fg(t.text.base)
    } else {
        bold(fg(t.text.base))
    };
    let mut segs = vec![pad(ins), Seg::new(td.title.clone(), title_style)];
    if *grows {
        // Title, gap, the extra text clipped to the room left, gap, close label.
        let room = inner.saturating_sub(tw + gap * 2 + sw(close));
        let text = locale::take_width(extra, room);
        segs.push(pad(gap));
        segs.push(seg(text.clone(), fg(t.text.muted)));
        segs.push(pad(gap + room.saturating_sub(sw(&text))));
    } else {
        let room = inner.saturating_sub(tw + gap * 2 + sw(close));
        let text = locale::take_width(extra, room);
        segs.push(pad(gap + room.saturating_sub(sw(&text))));
        segs.push(seg(text, fg(td.title_extra_color.unwrap_or(t.text.muted))));
        segs.push(pad(gap));
    }
    segs.push(seg(close, fg(t.text.muted)));
    SLine::new(segs).on_click(Some(Click::Custom("esc".into())))
}

// reason: many independent inputs; kept as a flat parameter list like its callers.
#[allow(clippy::too_many_arguments)]
pub(super) fn select_lines(
    sel: &mut Select,
    w: usize,
    term_h: usize,
    term_w: usize,
    size: Size,
    t: &Theme,
    kb: &Keybinds,
    new_designs: bool,
    cursor: &mut Option<(u16, u16)>,
) -> Vec<SLine> {
    let li = DIALOG_LIST_INSET;
    let mut out = Vec::new();
    select_title_lines(sel, w, t, new_designs, cursor, &mut out);
    out.push(SLine::blank());
    let items = sel.items();
    if items.is_empty() {
        select_empty_lines(sel, w, t, &mut out);
    } else {
        // Build all rows, then window to the list height.
        let vis = sel.visible();
        let selected_opt = vis.get(sel.selected).copied();
        let cx = OptRowCx {
            sel,
            t,
            w,
            new_designs,
            vis: &vis,
            selected_opt,
            flat: sel.flattened(),
            details_w: select_content_width((size.width() as usize).min(term_w)).max(1),
        };
        let mut rows: Vec<(SLine, Option<usize>)> = Vec::new();
        for item in &items {
            match item {
                Item::Header(c, first) => {
                    if !first {
                        rows.push((SLine::blank(), None));
                    }
                    rows.push((
                        SLine::new(vec![pad(li), Seg::new(c.clone(), bold(fg(t.accent(200))))]),
                        None,
                    ));
                }
                Item::Opt(i) => option_rows(&cx, *i, &mut rows),
            }
        }
        window_rows(sel, rows, selected_opt, term_h, &mut out);
    }
    // Footer row (`DialogFooter` at the list inset); without one, an empty box keeps the gap.
    let footer = sel.footer(kb);
    let footer: Vec<SLine> = if footer.is_empty() {
        vec![]
    } else {
        if new_designs {
            footer_band(&footer, w.saturating_sub(li * 2), li, term_w < 60, t)
        } else {
            footer_lines(&footer, w.saturating_sub(li * 2), term_w < 60, t, false)
                .into_iter()
                .map(|l| l.prefixed(&[pad(li)]))
                .collect()
        }
    };
    // A growing list keeps the footer at the bottom of its minimum height.
    if let Some(min) = sel.min_rows {
        let total = out.len() + 1 + footer.len() + 1;
        out.extend(std::iter::repeat_n(
            SLine::blank(),
            min.rows(term_h).saturating_sub(total),
        ));
    }
    out.push(SLine::blank());
    out.extend(footer);
    out.push(SLine::blank());
    out
}

/// Title row (or the in-title search input) and the filter input; sets `cursor` to the filter caret.
fn select_title_lines(
    sel: &Select,
    w: usize,
    t: &Theme,
    new_designs: bool,
    cursor: &mut Option<(u16, u16)>,
    out: &mut Vec<SLine>,
) {
    let li = DIALOG_LIST_INSET;
    let search_in_title = new_designs && sel.search_in_title && sel.render_filter;
    let title_style = if new_designs {
        fg(t.text.base)
    } else {
        bold(fg(t.text.base))
    };
    if search_in_title {
        let iw = w.saturating_sub(li * 2);
        let value = if sel.filter.is_empty() {
            &sel.placeholder
        } else {
            &sel.filter
        };
        let style = if sel.filter.is_empty() {
            fg(t.text.muted)
        } else {
            fg(t.text.base)
        };
        let mut title_segs = vec![pad(li), Seg::new(locale::take_width(value, iw), style)];
        let used = title_segs.iter().map(|s| s.width()).sum::<usize>();
        title_segs.push(pad(w.saturating_sub(used + 3 + li)));
        title_segs.push(seg("esc", fg(t.text.muted)));
        out.push(SLine::new(title_segs).on_click(Some(Click::Custom("esc".into()))));
        *cursor = Some(((li + sw(&sel.filter).min(iw)) as u16, 0));
    } else {
        let mut title_segs = vec![pad(li), Seg::new(sel.title.clone(), title_style)];
        if let Some(sfx) = &sel.title_suffix {
            title_segs.push(seg(sfx.clone(), fg(t.text.muted)));
        }
        let used: usize = title_segs.iter().map(|s| s.width()).sum();
        title_segs.push(pad(w.saturating_sub(used + 3 + li)));
        title_segs.push(seg("esc", fg(t.text.muted)));
        out.push(SLine::new(title_segs).on_click(Some(Click::Custom("esc".into()))));
        if new_designs && let Some(description) = &sel.description {
            out.push(SLine::new(vec![
                pad(li),
                seg(
                    locale::take_width(description, w.saturating_sub(li * 2)),
                    fg(t.text.muted),
                ),
            ]));
        }
    }
    if sel.render_filter && !search_in_title {
        out.push(SLine::blank());
        let iw = w.saturating_sub(li * 2);
        let line = if sel.filter.is_empty() {
            SLine::new(vec![
                pad(li),
                seg(locale::take_width(&sel.placeholder, iw), fg(t.text.muted)),
            ])
        } else {
            SLine::new(vec![
                pad(li),
                seg(
                    locale::take_width(&sel.filter, iw),
                    fg(t.text.formfield.focused),
                ),
            ])
        };
        *cursor = Some(((li + sw(&sel.filter).min(iw)) as u16, out.len() as u16));
        out.push(line);
    }
}

/// The "no results" / "no items" message of an empty list.
fn select_empty_lines(sel: &Select, w: usize, t: &Theme, out: &mut Vec<SLine>) {
    let li = DIALOG_LIST_INSET;
    let text = if !sel.filter.is_empty() && sel.render_filter {
        sel.no_match
            .clone()
            .unwrap_or_else(|| "No results found".into())
    } else {
        sel.empty
            .clone()
            .unwrap_or_else(|| "No items available".into())
    };
    let c = sel.empty_color.unwrap_or(t.text.muted);
    for l in wrap(
        &[seg(text, fg(c))],
        w.saturating_sub(li * 2).max(1),
        Wrap::Word,
    ) {
        out.push(SLine::new(l).prefixed(&[pad(li)]));
    }
}

/// Shared inputs of [`option_rows`].
struct OptRowCx<'a> {
    sel: &'a Select,
    t: &'a Theme,
    w: usize,
    new_designs: bool,
    vis: &'a [usize],
    selected_opt: Option<usize>,
    flat: bool,
    details_w: usize,
}

/// The row of option `i` (gutter, title, description, footer; filled when active) and its detail rows.
fn option_rows(cx: &OptRowCx, i: usize, rows: &mut Vec<(SLine, Option<usize>)>) {
    let (sel, t, w, new_designs) = (cx.sel, cx.t, cx.w, cx.new_designs);
    let li = DIALOG_LIST_INSET;
    let o = &sel.options[i];
    let active = cx.selected_opt == Some(i);
    let is_current = sel.current.as_deref() == Some(o.value.as_str());
    let text_c = if active {
        o.fg.unwrap_or(t.text.action.primary.focused)
    } else if is_current && !new_designs {
        t.text.formfield.selected
    } else {
        t.text.base
    };
    let secondary = if active && !new_designs {
        text_c
    } else if active {
        t.text.action.secondary.focused
    } else {
        t.text.muted
    };
    let mut st = fg(text_c);
    if active && !new_designs {
        st = st.add_modifier(Modifier::BOLD);
    }
    // The row spans 1..w-1 (scroll padding); a marker or gutter takes its cell plus
    // the row gap out of the left padding, so titles line up at the list inset.
    let mut segs = vec![pad(1)];
    if let Some(g) = &o.gutter {
        segs.push(pad(li - 3));
        let gs = if g.style.fg.is_none() {
            g.style.fg(text_c.tui())
        } else {
            g.style
        };
        segs.push(Seg::new(
            g.text.clone(),
            if active { gs.fg(text_c.tui()) } else { gs },
        ));
        segs.push(pad(1));
    } else if is_current {
        segs.push(pad(li - 3));
        segs.push(Seg::new(
            if new_designs { "▪" } else { "●" },
            fg(if new_designs {
                t.text.formfield.selected
            } else {
                text_c
            }),
        ));
        segs.push(pad(1));
    } else {
        segs.push(pad(li - 1));
    }
    let footer_active_only = o.footer_active_only.unwrap_or(sel.footer_active_only);
    let footer = if footer_active_only && !active {
        None
    } else if cx.flat {
        o.search_footer
            .clone()
            .or(o.category.clone())
            .or(o.footer.clone())
    } else {
        o.footer.clone()
    };
    let footer_w = footer.as_deref().map(sw).unwrap_or(0);
    let row_right = w.saturating_sub(1 + (li - 1));
    let used: usize = segs.iter().map(|s| s.width()).sum();
    let avail = row_right.saturating_sub(used + if footer_w > 0 { footer_w + 1 } else { 0 });
    let tw = o.title_width.unwrap_or(61);
    let title = if o.truncate_left {
        locale::truncate_left(&o.title, tw)
    } else {
        locale::truncate(&o.title, tw)
    };
    let mut text = vec![Seg::new(title, st)];
    if let Some(dsc) = &o.description
        && Some(dsc) != o.category.as_ref()
    {
        // The description shares the title's text node, so it is bold on the active row too.
        let mut ds = fg(secondary);
        if active && !new_designs {
            ds = ds.add_modifier(Modifier::BOLD);
        }
        text.push(seg(format!(" {dsc}"), ds));
    }
    segs.extend(clip(&text, avail));
    if let Some(f) = footer {
        let fc = match o.footer_color {
            Some(c) if !active => c,
            _ => secondary,
        };
        let used: usize = segs.iter().map(|s| s.width()).sum();
        segs.push(pad(row_right.saturating_sub(used + footer_w)));
        segs.push(seg(f, fg(fc)));
    }
    let mut line = SLine::new(segs).on_click(Some(Click::Custom(format!(
        "opt:{}",
        cx.vis.iter().position(|x| *x == i).unwrap_or(0)
    ))));
    if active {
        let bgc = o.bg.unwrap_or(t.background.action.primary.focused);
        let mut ss: Vec<Seg> = line.segs.iter().skip(1).cloned().collect();
        let used: usize = ss.iter().map(|s| s.width()).sum();
        ss.push(pad(w.saturating_sub(used + 2)));
        let ss: Vec<Seg> = ss
            .into_iter()
            .map(|s| Seg::new(s.text, s.style.bg(bgc.tui())))
            .collect();
        line.segs = std::iter::once(pad(1)).chain(ss).collect();
    }
    rows.push((line, Some(i)));
    for dline in &o.details {
        rows.push((
            SLine::new(vec![
                pad(li),
                seg(
                    locale::truncate_middle(dline, cx.details_w),
                    fg(t.text.muted),
                ),
            ]),
            None,
        ));
    }
}

/// Scrolls `sel` to keep the selected row visible and appends the rows within the list height.
fn window_rows(
    sel: &mut Select,
    rows: Vec<(SLine, Option<usize>)>,
    selected_opt: Option<usize>,
    term_h: usize,
    out: &mut Vec<SLine>,
) {
    let list_h = rows.len().min((term_h / 2).saturating_sub(6).max(1));
    // Keep the selected row visible with minimal scrolling.
    let sel_row = rows
        .iter()
        .position(|(_, i)| *i == selected_opt && i.is_some())
        .unwrap_or(0);
    if std::mem::take(&mut sel.center) {
        // `scrollToSelection(true)`: the selected row goes to the middle of the list.
        sel.scroll = sel_row.saturating_sub(list_h / 2);
    } else if sel.selected == 0 {
        sel.scroll = 0;
    }
    if sel_row < sel.scroll {
        sel.scroll = sel_row;
    }
    if sel_row >= sel.scroll + list_h {
        sel.scroll = sel_row + 1 - list_h;
    }
    sel.scroll = sel.scroll.min(rows.len().saturating_sub(list_h));
    out.extend(
        rows.into_iter()
            .skip(sel.scroll)
            .take(list_h)
            .map(|(l, _)| l),
    );
}
