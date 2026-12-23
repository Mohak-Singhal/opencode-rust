use super::*;

/// The row of option `i` (gutter, title, description, footer; filled when active) and its detail rows.
pub(super) fn option_rows(cx: &OptRowCx, i: usize, rows: &mut Vec<(SLine, Option<usize>)>) {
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
    let mut segs = if active && new_designs {
        vec![Seg::new("┃", fg(t.text.formfield.focused))]
    } else {
        vec![pad(1)]
    };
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
        let marker = line.segs.first().cloned().unwrap_or_else(|| pad(1));
        let mut ss: Vec<Seg> = line.segs.iter().skip(1).cloned().collect();
        let used: usize = ss.iter().map(|s| s.width()).sum();
        ss.push(pad(w.saturating_sub(used + 2)));
        let ss: Vec<Seg> = ss
            .into_iter()
            .map(|s| Seg::new(s.text, s.style.bg(bgc.tui())))
            .collect();
        line.segs = std::iter::once(marker).chain(ss).collect();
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
pub(super) fn window_rows(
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
