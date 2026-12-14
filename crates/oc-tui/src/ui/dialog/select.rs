//! The generic fuzzy select list: options, actions, filtering, grouping, and selection.

use super::footer::{Footer, FooterItem};
use super::fuzzy;
use crate::keymap::Keybinds;
use crate::ui::text::{Seg, fg, seg};

#[derive(Clone, Debug, Default)]
pub struct Opt {
    pub title: String,
    pub value: String,
    pub description: Option<String>,
    pub category: Option<String>,
    pub footer: Option<String>,
    pub footer_color: Option<crate::theme::Rgba>,
    /// Override the select-wide `footer_active_only` policy for this row.
    pub footer_active_only: Option<bool>,
    pub search_text: Option<String>,
    pub search_footer: Option<String>,
    pub gutter: Option<Seg>,
    pub disabled: bool,
    /// Override highlight colors (delete-confirm rows).
    pub bg: Option<crate::theme::Rgba>,
    pub fg: Option<crate::theme::Rgba>,
    pub title_width: Option<usize>,
    pub truncate_left: bool,
    pub details: Vec<String>,
}

impl Opt {
    pub fn new(title: impl Into<String>, value: impl Into<String>) -> Opt {
        Opt {
            title: title.into(),
            value: value.into(),
            ..Default::default()
        }
    }
    pub fn desc(mut self, d: impl Into<String>) -> Opt {
        self.description = Some(d.into());
        self
    }
    pub fn cat(mut self, c: impl Into<String>) -> Opt {
        self.category = Some(c.into());
        self
    }
    pub fn foot(mut self, f: impl Into<String>) -> Opt {
        self.footer = Some(f.into());
        self
    }
}

#[derive(Clone, Debug)]
pub struct Action {
    /// Keybind id (e.g. `session.delete`) or an inline key string prefixed with `key:`.
    pub id: String,
    pub title: String,
    pub right: bool,
    pub disabled: bool,
    pub hidden: bool,
    /// `selection: "none"`: a dialog-level action that works without a selected option. Other
    /// actions are disabled while nothing is selected.
    pub no_selection: bool,
}

impl Action {
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Action {
        Action {
            id: id.into(),
            title: title.into(),
            right: false,
            disabled: false,
            hidden: false,
            no_selection: false,
        }
    }
    /// A key handled by the dialog without a footer entry.
    pub fn key(key: &str) -> Action {
        Action {
            id: format!("key:{key}"),
            title: String::new(),
            right: false,
            disabled: false,
            hidden: true,
            no_selection: true,
        }
    }
    pub fn dialog_level(mut self) -> Action {
        self.no_selection = true;
        self
    }
    pub fn hidden(mut self, h: bool) -> Action {
        self.hidden = h;
        self
    }
    pub fn right(mut self) -> Action {
        self.right = true;
        self
    }
}

#[derive(Clone, Debug, Default)]
pub struct Select {
    pub title: String,
    /// Optional muted description shown below the title under new-designs.
    pub description: Option<String>,
    pub title_suffix: Option<String>,
    pub placeholder: String,
    pub options: Vec<Opt>,
    pub filter: String,
    pub selected: usize,
    pub scroll: usize,
    pub current: Option<String>,
    pub flat: bool,
    pub threshold: f64,
    pub skip_filter: bool,
    pub render_filter: bool,
    /// Replace the title row with the filter input under new-designs.
    pub search_in_title: bool,
    pub actions: Vec<Action>,
    /// Footer hints `(title, key)` (`footerHints`), on the left unless in `hints_right`.
    pub hints: Vec<(String, String)>,
    pub hints_right: Vec<(String, String)>,
    /// Free footer content placed before the left group.
    pub footer_text: Option<(String, crate::theme::Rgba)>,
    pub empty: Option<String>,
    pub empty_color: Option<crate::theme::Rgba>,
    pub no_match: Option<String>,
    pub can_back: bool,
    pub focus_current: bool,
    /// `locked`: input is ignored (e.g. while a dialog action runs).
    pub locked: bool,
    /// `moveTo(next, true)`: the next render scrolls the selected row to the middle of the list.
    pub center: bool,
    /// Only the selected row shows its footer (`/usage`: shared spend would look counted twice).
    pub footer_active_only: bool,
    /// `<box minHeight>` around a `grow` select (2.4.1, #64983): the rows from the title to the bottom padding fill
    /// at least this height, the list taking the extra rows so the footer stays at the bottom.
    pub min_rows: Option<MinRows>,
}

/// A select dialog's minimum height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MinRows {
    Fixed(usize),
    /// `DialogWorkspaces`' `fullHeight`: `max(8, min(16, rows - floor(rows / 4) - 2))` of the terminal's rows.
    Workspaces,
}

impl MinRows {
    pub fn rows(self, term_h: usize) -> usize {
        match self {
            MinRows::Fixed(n) => n,
            MinRows::Workspaces => term_h
                .saturating_sub(term_h / 4)
                .saturating_sub(2)
                .clamp(8, 16),
        }
    }
}

/// Display row of a select list.
#[derive(Clone, Debug)]
pub enum Item {
    Header(String, bool),
    Opt(usize),
}

impl Select {
    pub fn new(title: impl Into<String>, options: Vec<Opt>) -> Select {
        Select {
            title: title.into(),
            placeholder: "Search".into(),
            options,
            render_filter: true,
            focus_current: true,
            ..Default::default()
        }
    }

    /// Filtered option indices.
    pub fn filtered(&self) -> Vec<usize> {
        let enabled: Vec<usize> = (0..self.options.len())
            .filter(|i| !self.options[*i].disabled)
            .collect();
        if self.skip_filter || !self.render_filter || self.filter.is_empty() {
            return enabled;
        }
        let needle = self.filter.to_lowercase();
        let mut scored: Vec<(usize, f64)> = enabled
            .into_iter()
            .filter_map(|i| {
                let o = &self.options[i];
                let t = fuzzy(&needle, &o.title);
                let c = o.category.as_deref().and_then(|c| fuzzy(&needle, c));
                let s = o.search_text.as_deref().and_then(|s| fuzzy(&needle, s));
                if t.is_none() && c.is_none() && s.is_none() {
                    return None;
                }
                let score = t.unwrap_or(0.0) * 2.0 + c.unwrap_or(0.0) + s.unwrap_or(0.0);
                if score < self.threshold {
                    return None;
                }
                Some((i, score))
            })
            .collect();
        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        scored.into_iter().map(|(i, _)| i).collect()
    }

    pub(super) fn flattened(&self) -> bool {
        self.flat && !self.filter.is_empty()
    }

    pub fn items(&self) -> Vec<Item> {
        let idx = self.filtered();
        if self.flattened() {
            return idx.into_iter().map(Item::Opt).collect();
        }
        let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
        for i in idx {
            let c = self.options[i].category.clone().unwrap_or_default();
            match groups.iter_mut().find(|(k, _)| *k == c) {
                Some((_, v)) => v.push(i),
                None => groups.push((c, vec![i])),
            }
        }
        let mut out = Vec::new();
        for (gi, (c, v)) in groups.into_iter().enumerate() {
            if !c.is_empty() {
                out.push(Item::Header(c, gi == 0));
            }
            out.extend(v.into_iter().map(Item::Opt));
        }
        out
    }

    pub fn visible(&self) -> Vec<usize> {
        self.items()
            .into_iter()
            .filter_map(|i| if let Item::Opt(o) = i { Some(o) } else { None })
            .collect()
    }

    pub fn selected_opt(&self) -> Option<&Opt> {
        let v = self.visible();
        v.get(self.selected).map(|i| &self.options[*i])
    }

    pub fn selected_value(&self) -> Option<String> {
        self.selected_opt().map(|o| o.value.clone())
    }

    pub fn move_by(&mut self, d: isize) {
        let n = self.visible().len() as isize;
        if n == 0 {
            return;
        }
        self.selected = (((self.selected as isize + d) % n + n) % n) as usize;
        self.center = true;
    }

    pub fn move_to(&mut self, i: usize) {
        let n = self.visible().len();
        if n > 0 {
            self.selected = i.min(n - 1);
        }
    }

    pub fn set_filter(&mut self, f: String) {
        self.filter = f;
        self.selected = 0;
        self.scroll = 0;
    }

    /// Jump to the current option.
    pub fn focus_current_option(&mut self) {
        if !self.focus_current {
            return;
        }
        if let Some(cur) = &self.current
            && let Some(p) = self
                .visible()
                .iter()
                .position(|i| &self.options[*i].value == cur)
        {
            self.selected = p;
            self.center = true;
        }
    }

    /// `isActionDisabled`: explicitly disabled, or needing a selection while there is none.
    pub fn action_disabled(&self, a: &Action) -> bool {
        a.disabled || (!a.no_selection && self.selected_opt().is_none())
    }

    fn visible_actions(&self, kb: &Keybinds) -> Vec<usize> {
        (0..self.actions.len())
            .filter(|i| !self.actions[*i].hidden && !action_label(&self.actions[*i], kb).is_empty())
            .collect()
    }

    /// The legacy footer: actions and hints split by side.
    pub fn footer(&self, kb: &Keybinds) -> Footer {
        let mut f = Footer::default();
        if let Some((text, c)) = &self.footer_text {
            f.children = vec![seg(text.clone(), fg(*c))];
        }
        for i in self.visible_actions(kb) {
            let a = &self.actions[i];
            let item = FooterItem {
                title: a.title.clone(),
                key: Some(action_label(a, kb)),
                color: None,
                disabled: self.action_disabled(a),
            };
            if a.right {
                f.primary.push(item)
            } else {
                f.secondary.push(item)
            }
        }
        f.secondary.extend(
            self.hints
                .iter()
                .map(|(t, k)| FooterItem::new(t.clone(), k.clone())),
        );
        f.primary.extend(
            self.hints_right
                .iter()
                .map(|(t, k)| FooterItem::new(t.clone(), k.clone())),
        );
        f
    }
}

pub fn action_label(a: &Action, kb: &Keybinds) -> String {
    match a.id.strip_prefix("key:") {
        Some(k) => k.to_string(),
        None => kb.shortcut(&a.id),
    }
}
