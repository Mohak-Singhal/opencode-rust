//! Diff viewer (`src/feature-plugins/system/diff-viewer*.tsx`): the full-screen `diff` route on the
//! home screen, and inside a session the side panel, docked beside the transcript or taking over
//! the screen. Docked panels and narrow full screens share the compact layout (no file tree, flush
//! cards and a footer).

use super::{App, Route, Toast};
use crate::api::types::FileDiff;
use crate::keymap::{Match, Stroke};
use crate::theme::{Rgba, Theme, tint};
use crate::ui::dialog::{Dialog, Opt, Select, Size};
use crate::ui::text::*;
use crate::util::locale::{self, width as sw};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use std::collections::{BTreeMap, HashSet};

mod keys;
mod patches;
mod render;
mod tree;

const MIN_SPLIT_WIDTH: usize = 100;
const FILE_TREE_MIN_WIDTH: u16 = 30;
const FILE_TREE_MAX_WIDTH: u16 = 40;
const FULL_INSET: u16 = 2;
/// The full layout keeps its file tree and inset cards only while its patches stay as wide as the
/// narrowest docked panel, an equal split at the host's split threshold.
pub const FULL_LAYOUT_MIN_WIDTH: u16 =
    FILE_TREE_MIN_WIDTH + FULL_INSET * 2 + super::panel::SESSION_PANEL_SPLIT_MIN_WIDTH / 2;
const FILE_TREE_STATUS_WIDTH: usize = 1;
const CONTEXT_LINES: u32 = 12;

pub fn source_label(mode: &str) -> (&'static str, &'static str) {
    match mode {
        "committed" => ("Committed", "Branch commits only"),
        "working" => ("Uncommitted", "Local changes only"),
        "turn" => ("Last turn", "Latest session turn"),
        _ => ("All", "Branch + local changes"),
    }
}

fn needs_base(mode: &str) -> bool {
    mode == "branch" || mode == "committed"
}

/// Where a viewer is shown and with how much room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiffLayout {
    pub width: u16,
    /// The side panel docked beside the transcript.
    pub docked: bool,
    /// Docked panels only take keys while focused; full screen always does.
    pub focused: bool,
    /// Shown as the session panel (full screen or docked) rather than the home route.
    pub panel: bool,
}

impl Default for DiffLayout {
    fn default() -> Self {
        DiffLayout {
            width: 100,
            docked: false,
            focused: true,
            panel: false,
        }
    }
}

impl DiffLayout {
    pub fn compact(&self) -> bool {
        self.docked || self.width < FULL_LAYOUT_MIN_WIDTH
    }
    fn inset(&self) -> u16 {
        if self.compact() { 0 } else { FULL_INSET }
    }
    /// The side panel sits on the raised surface; full screen keeps the base background.
    fn surface(&self, t: &Theme) -> Rgba {
        if self.docked {
            t.background.raised.base
        } else {
            t.background.base
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct DiffViewer {
    pub mode: String,
    pub session: Option<String>,
    pub location: String,
    pub files: Vec<FileDiff>,
    pub loading: bool,
    pub error: bool,
    pub base: Option<String>,
    pub base_loaded: bool,
    pub selected_base: Option<String>,
    pub reviewed: HashSet<String>,
    pub view: Option<String>,
    pub scroll: usize,
    pub selected: Option<usize>,
    /// Single-patch mode: the last file was marked reviewed with nothing after it, so `m` stays put.
    pub exhausted: Option<usize>,
    pub file_starts: Vec<(usize, usize)>,
    pub hunk_starts: Vec<usize>,
    pub total: usize,
    pub viewport: usize,
    pub return_route: Option<Route>,
    pub request: u64,
    /// The layout of the last frame.
    pub layout: DiffLayout,
}

/// File tree row.
#[derive(Clone, Debug, PartialEq)]
pub struct TreeRow {
    pub depth: usize,
    pub name: String,
    pub file: Option<usize>,
}

/// Build the file tree rows (`buildFileTree` + `flattenFileTree`): directories before files, names
/// in code-unit order, single-child directory chains collapsed.
pub fn tree_rows(files: &[FileDiff]) -> Vec<TreeRow> {
    #[derive(Default)]
    struct Node {
        dirs: BTreeMap<String, Node>,
        files: Vec<(String, usize)>,
    }
    let mut root = Node::default();
    for (i, f) in files.iter().enumerate() {
        let parts: Vec<&str> = f.file.split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            continue;
        }
        let mut cur = &mut root;
        for p in &parts[..parts.len() - 1] {
            cur = cur.dirs.entry(p.to_string()).or_default();
        }
        cur.files.push((parts.last().unwrap_or(&"").to_string(), i));
    }
    fn walk(node: &Node, depth: usize, out: &mut Vec<TreeRow>) {
        for (name, child) in &node.dirs {
            let mut name = name.clone();
            let mut c = child;
            while c.files.is_empty() && c.dirs.len() == 1 {
                let (n, next) = c.dirs.iter().next().unwrap();
                name = format!("{name}/{n}");
                c = next;
            }
            out.push(TreeRow {
                depth,
                name,
                file: None,
            });
            walk(c, depth + 1, out);
        }
        let mut files = node.files.clone();
        files.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        for (name, i) in files {
            out.push(TreeRow {
                depth,
                name,
                file: Some(i),
            });
        }
    }
    let mut out = Vec::new();
    walk(&root, 0, &mut out);
    out
}

/// `orderedPatchFileIndexes`: patches follow the tree.
pub fn patch_order(files: &[FileDiff]) -> Vec<usize> {
    tree_rows(files)
        .into_iter()
        .filter_map(|r| r.file)
        .collect()
}

/// Directory chain truncation: `a/b/c/d` → `…/c/d`.
pub fn truncate_chain(name: &str, max: usize) -> String {
    if sw(name) <= max {
        return name.to_string();
    }
    let mut kept: Vec<&str> = Vec::new();
    let mut width = sw("…/");
    for seg in name.split('/').rev() {
        let next = sw(seg) + usize::from(!kept.is_empty());
        if width + next > max {
            break;
        }
        kept.insert(0, seg);
        width += next;
    }
    if kept.is_empty() {
        return locale::truncate_file_path(name, max);
    }
    format!("…/{}", kept.join("/"))
}

fn is_image(file: &str) -> bool {
    matches!(
        file.rsplit('.').next().map(|e| e.to_lowercase()).as_deref(),
        Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "avif" | "bmp" | "ico")
    )
}

const DIFF_IDS: &[&str] = &[
    "diff.close",
    "diff.down",
    "diff.up",
    "diff.page.down",
    "diff.page.up",
    "diff.half_page.down",
    "diff.half_page.up",
    "diff.first",
    "diff.last",
    "diff.next_hunk",
    "diff.previous_hunk",
    "diff.next_file",
    "diff.previous_file",
    "diff.toggle_file_tree",
    "diff.single_patch",
    "diff.switch_source",
    "diff.toggle_view",
    "diff.toggle_fullscreen",
    "diff.mark_reviewed",
    "diff.help",
];

impl App {
    /// A fresh viewer for `session` (the side panel) or the home route.
    fn new_diff_viewer(&self, session: Option<String>) -> DiffViewer {
        let mut mode = self
            .diff_memory
            .clone()
            .or_else(|| self.config.str("diffs.source").map(|s| s.to_string()))
            .unwrap_or_else(|| "branch".into());
        let sources = ["branch", "committed", "working", "turn"];
        if !sources.contains(&mode.as_str()) || (mode == "turn" && session.is_none()) {
            mode = "branch".into();
        }
        DiffViewer {
            mode,
            session,
            location: self.location_dir(),
            ..Default::default()
        }
    }

    /// `/diff`: inside a session it toggles the side panel; on the home screen it opens the
    /// full-screen route.
    pub fn open_diff(&mut self) {
        self.dialogs.clear();
        if matches!(&self.route, Route::Plugin(n) if n == "diff") {
            return;
        }
        if let Some(sid) = self.session_id().map(|s| s.to_string()) {
            if self.active_panel().is_some_and(|p| p.name == "diff") {
                self.close_panel();
                return;
            }
            let fullscreen = self.config.bool("diffs.fullscreen") == Some(true);
            self.diff = Some(self.new_diff_viewer(Some(sid.clone())));
            self.open_panel(
                "diff",
                &sid,
                if fullscreen {
                    super::panel::Presentation::Fullscreen
                } else {
                    super::panel::Presentation::Panel
                },
            );
            self.load_diff();
            return;
        }
        let mut d = self.new_diff_viewer(None);
        d.return_route = Some(self.route.clone());
        self.diff = Some(d);
        self.route = Route::Plugin("diff".into());
        self.load_diff();
        self.dirty = true;
    }

    pub fn close_diff(&mut self) {
        self.dialogs.clear();
        if self.panel.as_ref().is_some_and(|p| p.name == "diff")
            && !matches!(&self.route, Route::Plugin(n) if n == "diff")
        {
            self.close_panel();
            return;
        }
        let back = self
            .diff
            .take()
            .and_then(|d| d.return_route)
            .unwrap_or(Route::Home);
        self.route = back;
        self.dirty = true;
    }

    pub fn load_diff(&mut self) {
        let Some(d) = self.diff.as_mut() else { return };
        d.loading = true;
        d.error = false;
        d.request += 1;
        let req = d.request;
        let c = self.client.clone();
        let mode = d.mode.clone();
        let session = d.session.clone();
        let dir = d.location.clone();
        let selected = d.selected_base.clone();
        self.spawn(
            async move {
                if mode == "turn"
                    && let Some(s) = session
                {
                    return Ok((None, c.session_diff(&s, CONTEXT_LINES).await?));
                }
                let base = if needs_base(&mode) {
                    match selected {
                        Some(b) => Some(b),
                        None => c.vcs_base(Some(&dir)).await?.and_then(|b| {
                            b.get("ref").and_then(|r| r.as_str()).map(|s| s.to_string())
                        }),
                    }
                } else {
                    None
                };
                if mode == "committed" && base.is_none() {
                    return Ok((None, vec![]));
                }
                let files = c
                    .vcs_diff(&mode, base.as_deref(), CONTEXT_LINES, Some(&dir))
                    .await?;
                Ok((base, files))
            },
            move |app, r| {
                let Some(d) = app.diff.as_mut() else { return };
                if d.request != req {
                    return;
                }
                d.loading = false;
                d.base_loaded = true;
                match r {
                    Ok((base, files)) => {
                        d.base = base;
                        d.files = files;
                        d.reviewed.clear();
                        d.selected = None;
                        d.exhausted = None;
                    }
                    Err(_) => d.error = true,
                }
                app.dirty = true;
            },
        );
    }

    fn diff_tree_enabled(&self) -> bool {
        self.config.bool("diffs.tree").unwrap_or(true)
    }

    fn diff_tree_shown(&self, l: &DiffLayout) -> bool {
        !l.compact()
            && self.diff_tree_enabled()
            && self.diff.as_ref().is_some_and(|d| !d.files.is_empty())
    }

    fn diff_tree_width(l: &DiffLayout) -> u16 {
        (l.width / 4).clamp(FILE_TREE_MIN_WIDTH, FILE_TREE_MAX_WIDTH)
    }

    fn diff_detail(&self) -> Option<String> {
        let d = self.diff.as_ref()?;
        if d.mode == "turn" {
            return if d.error {
                Some("Diff unavailable".into())
            } else {
                None
            };
        }
        if d.mode == "working" {
            return Some("vs HEAD".into());
        }
        if d.error {
            return Some("Base or diff unavailable".into());
        }
        if d.loading {
            return Some("Resolving diff…".into());
        }
        match &d.base {
            None => Some("Base not reported".into()),
            Some(b) => Some(format!(
                "vs {}",
                b.trim_start_matches("refs/heads/")
                    .trim_start_matches("refs/remotes/")
            )),
        }
    }

    fn diff_single(&self) -> bool {
        self.config.bool("diffs.single").unwrap_or(false)
    }

    /// The file at the top of the patch view.
    fn diff_current_file(&self, d: &DiffViewer) -> Option<usize> {
        d.file_starts
            .iter()
            .rev()
            .find(|(_, s)| *s <= d.scroll)
            .map(|(f, _)| *f)
            .or_else(|| d.file_starts.first().map(|(f, _)| *f))
    }

    fn visible_files(&self) -> Vec<usize> {
        let Some(d) = &self.diff else { return vec![] };
        let order = patch_order(&d.files);
        if self.diff_single() {
            return d
                .selected
                .or_else(|| order.first().copied())
                .into_iter()
                .collect();
        }
        order
    }

    pub fn diff_click(&mut self, what: &str) {
        match what {
            "diff.switch_source" => {
                self.focus_panel();
                self.open_diff_source();
                return;
            }
            "diff.help" => {
                self.open_diff_help();
                return;
            }
            "diff.close" => {
                self.close_diff();
                return;
            }
            "diff.focus" => {
                self.focus_panel();
                return;
            }
            _ => {}
        }
        if let Some(i) = what
            .strip_prefix("diff.file:")
            .and_then(|s| s.parse::<usize>().ok())
        {
            self.focus_panel();
            let start = self
                .diff
                .as_ref()
                .and_then(|d| d.file_starts.iter().find(|(f, _)| *f == i).map(|(_, s)| *s));
            if let Some(dv) = self.diff.as_mut() {
                dv.selected = Some(i);
                dv.exhausted = None;
            }
            if self.diff_single() {
                self.diff_scroll_to(0);
            } else if let Some(s) = start {
                self.diff_scroll_to(s);
            }
        }
    }

    pub fn diff_toast_unavailable(&mut self) {
        self.toast(Toast::new("warning", "Diff unavailable"));
    }
}

#[cfg(test)]
mod tests;
