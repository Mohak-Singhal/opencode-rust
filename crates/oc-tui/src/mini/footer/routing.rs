//! Prompt and panel routing: open routes, tabs, and route/layout synchronization.

use super::{Footer, FooterAction};
use crate::mini::panels::{Panel, PanelKind};
use crate::mini::types::{FooterView, PromptRoute};

impl Footer {
    pub fn prompt_active(&self) -> bool {
        matches!(self.view, FooterView::Prompt) && self.route == PromptRoute::Composer
    }

    pub(super) fn panel_open(&self) -> bool {
        matches!(self.view, FooterView::Permission(_) | FooterView::Form(_))
            || (matches!(self.view, FooterView::Prompt)
                && matches!(
                    self.route,
                    PromptRoute::QueuedMenu
                        | PromptRoute::SubagentMenu
                        | PromptRoute::Command
                        | PromptRoute::Agent
                        | PromptRoute::Model
                        | PromptRoute::Variant
                        | PromptRoute::Settings
                ))
    }

    pub(super) fn inspecting(&self) -> bool {
        matches!(self.view, FooterView::Prompt) && matches!(self.route, PromptRoute::Subagent(_))
    }

    /// `promptView()`.
    pub(super) fn prompt_view(&self) -> String {
        match &self.view {
            FooterView::Prompt => match self.route {
                PromptRoute::Composer => "prompt".into(),
                _ => self.route.name().into(),
            },
            v => v.kind().into(),
        }
    }

    pub(super) fn base_bindings_enabled(&self) -> bool {
        !matches!(
            self.prompt_view().as_str(),
            "command"
                | "skill"
                | "model"
                | "variant"
                | "settings"
                | "queued-menu"
                | "subagent-menu"
        )
    }

    pub(super) fn open_route(&mut self, next: PromptRoute) {
        self.panel = match &next {
            PromptRoute::Command => Some(Panel::new(PanelKind::Command)),
            PromptRoute::Agent => Some(Panel::new(PanelKind::Agent)),
            PromptRoute::Model => Some(Panel::new(PanelKind::Model)),
            PromptRoute::Variant => Some(Panel::new(PanelKind::Variant)),
            PromptRoute::Settings => Some(Panel::new(PanelKind::Settings)),
            PromptRoute::SubagentMenu => Some(Panel::new(PanelKind::Subagent)),
            PromptRoute::QueuedMenu => Some(Panel::new(PanelKind::Queued)),
            _ => None,
        };
        if next != PromptRoute::Composer {
            self.finish_startup();
        }
        self.route = next;
        self.actions.push(FooterAction::SubagentSelect(None));
        self.composer.view_changed(&self.prompt_view());
        self.sync_layout();
    }

    pub(super) fn close_panel(&mut self) {
        self.panel = None;
        self.route = PromptRoute::Composer;
        self.composer.view_changed(&self.prompt_view());
        self.sync_layout();
    }

    pub(super) fn open_tab(&mut self, session_id: String) {
        self.panel = None;
        self.route = PromptRoute::Subagent(session_id.clone());
        self.inspector.reset();
        self.actions
            .push(FooterAction::SubagentSelect(Some(session_id)));
        self.composer.view_changed(&self.prompt_view());
        self.finish_startup();
        self.sync_layout();
    }

    pub(super) fn cycle_tab(&mut self, dir: i64) {
        let tabs = &self.subagent.tabs;
        if tabs.is_empty() {
            return;
        }
        let current = match &self.route {
            PromptRoute::Subagent(id) => tabs
                .iter()
                .position(|t| &t.session_id == id)
                .map(|i| i as i64)
                .unwrap_or(-1),
            _ => -1,
        };
        let n = tabs.len() as i64;
        let index = if current == -1 {
            0
        } else {
            (current + dir + n) % n
        };
        let id = tabs[index as usize].session_id.clone();
        self.open_tab(id);
    }

    /// Route effects: close menus whose data went away and panels when a blocker shows.
    pub(super) fn sync_routes(&mut self) {
        if let PromptRoute::Subagent(id) = &self.route
            && !self.subagent.tabs.iter().any(|t| &t.session_id == id)
        {
            self.route = PromptRoute::Composer;
            self.actions.push(FooterAction::SubagentSelect(None));
            self.composer.view_changed(&self.prompt_view());
        }
        if self.route == PromptRoute::SubagentMenu && self.subagent.tabs.is_empty() {
            self.close_panel();
        }
        if self.route == PromptRoute::QueuedMenu && self.queued.is_empty() {
            self.close_panel();
        }
        if !matches!(self.view, FooterView::Prompt)
            && matches!(
                self.route,
                PromptRoute::Command
                    | PromptRoute::Agent
                    | PromptRoute::Model
                    | PromptRoute::Variant
                    | PromptRoute::Settings
                    | PromptRoute::QueuedMenu
                    | PromptRoute::SubagentMenu
            )
        {
            self.close_panel();
        }
    }

    fn sync_layout(&mut self) {
        if self.route != PromptRoute::Composer {
            self.finish_startup();
        }
        if matches!(self.view, FooterView::Prompt) {
            self.apply_height();
        }
    }
}
