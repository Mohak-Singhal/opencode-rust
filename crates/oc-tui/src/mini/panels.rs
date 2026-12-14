//! Footer panels (`src/mini/footer.command.tsx`): the command palette and the agent, model,
//! variant, settings, subagent and pending-prompt pickers, all built on the searchable panel
//! controller and `PanelShell`.

use super::cell::{Buffer, Color, StyledChunk, attr};
use super::fuzzysort;
use super::menu::{
    FOOTER_COMPACT_WIDTH, FooterTone, MenuItem, MenuState, MenuView, footer_menu_text,
};
use super::motion;
use super::textarea::TextArea;
use super::theme::FooterTheme;
use super::types::*;
use super::verbosity::{
    WORK_SPINNER_NAMES, match_mini_verbosity, verbosity_change, verbosity_label,
};
use crate::util::locale::{self, width as sw};

mod entries;
mod render;

const PANEL_PAD: usize = 2;
pub const PANEL_LIST_ROWS: usize = 10;
pub const PANEL_FRAME_ROWS: usize = 6;
pub const RUN_COMMAND_PANEL_ROWS: usize = PANEL_LIST_ROWS + PANEL_FRAME_ROWS;
pub const SUBAGENT_LIST_ROWS: usize = 12;
pub const RUN_SUBAGENT_PANEL_ROWS: usize = SUBAGENT_LIST_ROWS + PANEL_FRAME_ROWS;

fn panel_pad(mono: bool) -> usize {
    if mono { 1 } else { PANEL_PAD }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PanelLayout {
    pub compact: bool,
    pub frame: usize,
    pub limit: usize,
}

/// `footerPanelLayout(height, limit)`.
pub fn footer_panel_layout(height: usize, limit: usize) -> PanelLayout {
    let available = height.saturating_sub(1).max(3);
    let compact = available < limit + PANEL_FRAME_ROWS;
    let frame = if compact { 2 } else { PANEL_FRAME_ROWS };
    PanelLayout {
        compact,
        frame,
        limit: 1.max(limit.min(available.saturating_sub(frame))),
    }
}

fn count_label(count: usize, total: usize, query: &str) -> String {
    if query.trim().is_empty() {
        format!("{total}")
    } else {
        format!("{count}/{total}")
    }
}

fn subagent_status_label(s: SubagentStatus) -> &'static str {
    match s {
        SubagentStatus::Completed => "done",
        SubagentStatus::Cancelled => "cancelled",
        SubagentStatus::Error => "error",
        SubagentStatus::Running => "running",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelKind {
    Command,
    Agent,
    Model,
    Variant,
    Settings,
    Subagent,
    Queued,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PanelAction {
    Agent,
    Model,
    Editor,
    Queued,
    Subagent,
    Status,
    VariantCycle,
    VariantList,
    Settings,
    Slash(String),
    Clear,
    Exit,
    PickAgent(String),
    PickModel(ModelSel),
    PickVariant(Option<String>),
    Setting(&'static str),
    PickSubagent(String),
    PickQueued(QueuedPrompt),
}

#[derive(Clone, Debug, PartialEq)]
pub struct PanelEntry {
    pub item: MenuItem,
    pub keywords: String,
    pub action: PanelAction,
    pub current: bool,
    pub provider_id: String,
    pub provider_name: String,
}

impl PanelEntry {
    fn new(category: &str, display: &str, action: PanelAction) -> PanelEntry {
        PanelEntry {
            item: MenuItem {
                display: display.into(),
                category: Some(category.into()),
                ..Default::default()
            },
            keywords: String::new(),
            action,
            current: false,
            provider_id: String::new(),
            provider_name: String::new(),
        }
    }
    fn footer(mut self, f: Option<String>) -> PanelEntry {
        self.item.footer = f;
        self
    }
    fn keywords(mut self, k: impl Into<String>) -> PanelEntry {
        self.keywords = k.into();
        self
    }
}

/// Data the panels read from the footer.
pub struct PanelData {
    pub subagents: Vec<SubagentTab>,
    pub queued: Vec<QueuedPrompt>,
    pub variants: Vec<String>,
    pub variant_cycle: String,
    pub clear_shortcut: String,
    pub agents: Vec<RunAgent>,
    pub current_agent: Option<String>,
    pub providers: Option<Vec<RunProvider>>,
    pub current_model: Option<ModelSel>,
    pub current_variant: Option<String>,
    pub settings: MiniSettings,
    pub current_subagent: Option<String>,
    pub undo_shortcut: String,
    pub delete_shortcut: String,
}

/// What a panel key produced.
#[derive(Clone, Debug, PartialEq)]
pub enum PanelOutcome {
    None,
    Close,
    Select(PanelAction),
    /// Settings left/right change (`direction`).
    Change(PanelAction, i32),
    Undo(QueuedPrompt),
    Delete(QueuedPrompt),
}

pub struct Panel {
    pub kind: PanelKind,
    pub input: TextArea,
    pub menu: MenuState,
    group_offset: i64,
    prev_selected: i64,
    /// Subagent picker: show running (true) or finished tabs.
    pub active: bool,
    /// Settings: the key being saved.
    pub saving: Option<&'static str>,
    revealed: bool,
}

impl Panel {
    pub fn new(kind: PanelKind) -> Panel {
        Panel {
            kind,
            input: TextArea::new(),
            menu: MenuState::default(),
            group_offset: 0,
            prev_selected: -1,
            active: true,
            saving: None,
            revealed: false,
        }
    }

    pub fn query(&self) -> String {
        self.input.plain_text().to_string()
    }

    fn list_limit(&self) -> usize {
        match self.kind {
            PanelKind::Subagent | PanelKind::Queued => SUBAGENT_LIST_ROWS,
            _ => PANEL_LIST_ROWS,
        }
    }

    pub fn layout(&self, term_height: usize) -> PanelLayout {
        footer_panel_layout(term_height, self.list_limit())
    }

    /// Reconcile the selection with the item count (the controller's effects); reveal the current
    /// item once when the query is empty.
    pub fn sync(&mut self, d: &PanelData, term_height: usize) {
        let items = self.items(d);
        let limit = self.layout(term_height).limit as i64;
        self.menu.reconcile(items.len() as i64, limit);
        if !self.revealed && self.query().trim().is_empty() {
            if let Some(i) = items.iter().position(|e| e.current) {
                self.menu.reveal(i as i64, items.len() as i64, limit);
            }
            self.revealed = true;
        }
    }

    /// Rows the panel reports (`menu.rows() + frame`) for the subagent/queued routes.
    pub fn reported_rows(&self, d: &PanelData, term_height: usize) -> usize {
        let l = self.layout(term_height);
        self.menu.rows(self.items(d).len(), l.limit) + l.frame
    }

    /// Key handling (`useKeyboard` in the controller plus the input field). `name`/`ctrl` from the stroke.
    pub fn key(
        &mut self,
        d: &PanelData,
        term_height: usize,
        s: &crate::keymap::Stroke,
    ) -> PanelOutcome {
        let items = self.items(d);
        let limit = self.layout(term_height).limit as i64;
        let count = items.len() as i64;
        let selected = items.get(self.menu.selected as usize).cloned();
        let name = s.name.to_lowercase();
        let ctrl = s.ctrl && !s.meta && !s.shift && !s.super_;
        if self.kind == PanelKind::Settings
            && (name == "left" || name == "right")
            && !s.ctrl
            && !s.meta
        {
            if let Some(item) = selected {
                return PanelOutcome::Change(item.action, if name == "left" { -1 } else { 1 });
            }
            return PanelOutcome::None;
        }
        if self.kind == PanelKind::Subagent && name == "tab" {
            self.active = !self.active;
            self.menu.reset();
            return PanelOutcome::None;
        }
        if self.kind == PanelKind::Subagent && name == "up" && self.menu.selected == 0 {
            return PanelOutcome::Close;
        }
        if name == "escape" || (ctrl && name == "c") {
            return PanelOutcome::Close;
        }
        if name == "up" || (ctrl && name == "p") {
            self.menu.move_by(-1, count, limit);
            return PanelOutcome::None;
        }
        if name == "down" || (ctrl && name == "n") {
            self.menu.move_by(1, count, limit);
            return PanelOutcome::None;
        }
        if name == "pageup" {
            self.menu
                .reveal(self.menu.selected - (limit - 1).max(1), count, limit);
            return PanelOutcome::None;
        }
        if name == "pagedown" {
            self.menu
                .reveal(self.menu.selected + (limit - 1).max(1), count, limit);
            return PanelOutcome::None;
        }
        if name == "home" {
            self.menu.reveal(0, count, limit);
            return PanelOutcome::None;
        }
        if name == "end" {
            self.menu.reveal(i64::MAX / 2, count, limit);
            return PanelOutcome::None;
        }
        if name == "return" {
            return match selected {
                Some(item) if self.kind == PanelKind::Settings => {
                    PanelOutcome::Change(item.action, 1)
                }
                Some(item) => PanelOutcome::Select(item.action),
                None => PanelOutcome::None,
            };
        }
        if ctrl && name == "u" {
            self.input.set_text("");
            self.menu.reset();
            return PanelOutcome::None;
        }
        // The search input.
        let before = self.query();
        if let Some(c) = s.is_char() {
            self.input.insert_text(&c.to_string());
        } else if name == "backspace" {
            self.input.delete_char_backward();
        } else if name == "delete" || (ctrl && name == "d") {
            self.input.delete_char();
        } else if name == "left" || (ctrl && name == "b") {
            self.input.move_left();
        } else if name == "right" || (ctrl && name == "f") {
            self.input.move_right();
        } else if ctrl && name == "a" {
            self.input.buffer_home();
        } else if ctrl && name == "e" {
            self.input.buffer_end();
        } else if ctrl && name == "w" {
            self.input.delete_word_backward();
        } else if ctrl && name == "k" {
            self.input.delete_to_line_end();
        }
        if self.query() != before {
            self.menu.reset();
        }
        PanelOutcome::None
    }

    pub fn paste(&mut self, text: &str) {
        let line = text.replace(['\r', '\n'], " ");
        self.input.insert_text(&line);
        self.menu.reset();
    }
}

/// Settings change for `key` in `direction` (`change(item, direction)`).
pub fn setting_change(
    key: &str,
    settings: &MiniSettings,
    direction: i32,
) -> Option<MiniSettingChange> {
    match key {
        "verbosity" => verbosity_change(settings, if direction < 0 { -1 } else { 1 }),
        "work_spinner" => {
            let n = WORK_SPINNER_NAMES.len() as i32;
            let i = WORK_SPINNER_NAMES
                .iter()
                .position(|s| *s == settings.work_spinner)
                .map(|i| i as i32)
                .unwrap_or(-1);
            Some(MiniSettingChange::WorkSpinner(
                WORK_SPINNER_NAMES[((i + direction + n) % n) as usize].to_string(),
            ))
        }
        "mono" => Some(MiniSettingChange::Mono(!settings.mono)),
        "thinking" => Some(MiniSettingChange::Thinking(!settings.thinking)),
        "tools" => Some(MiniSettingChange::Tools(!settings.tools)),
        "shell_output" => Some(MiniSettingChange::ShellOutput(!settings.shell_output)),
        "turn_summary" => Some(MiniSettingChange::TurnSummary(!settings.turn_summary)),
        "footer" => Some(MiniSettingChange::Footer(!settings.footer)),
        "splash" => Some(MiniSettingChange::Splash(!settings.splash)),
        _ => None,
    }
}
