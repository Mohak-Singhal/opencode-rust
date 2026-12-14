//! The footer height policy: status rows, prompt layout, placed images, and resize.

use super::{FORM_ROWS, Footer, PERMISSION_ROWS};
use crate::mini::cell::{Color, StyledChunk};
use crate::mini::panels::{self, footer_panel_layout};
use crate::mini::prompt::{PromptLayout, TEXTAREA_MIN_ROWS, footer_prompt_layout};
use crate::mini::subagent_view::SUBAGENT_INSPECTOR_ROWS;
use crate::mini::text::{WrapMode, layout};
use crate::mini::types::{FooterView, PromptRoute};
use crate::util::locale::width as sw;

impl Footer {
    pub(super) fn status_rows(&self) -> usize {
        let text = self
            .status_sections()
            .iter()
            .map(|g| g.parts.iter().map(|p| p.0.as_str()).collect::<String>())
            .collect::<Vec<_>>()
            .join(if self.settings.mono { " - " } else { " · " });
        let w = self.status_width();
        if sw(&text) <= w && !text.contains('\n') {
            return 1;
        }
        layout(
            &[StyledChunk::plain(text, Color::WHITE)],
            w,
            WrapMode::Word,
            false,
        )
        .len()
        .max(1)
    }

    pub(super) fn prompt_layout(&self) -> PromptLayout {
        self.composer.layout(self, self.term_width)
    }

    /// The prompt's image previews of the last render, decoded (boxes in footer cells, `fit: "fit"`).
    pub fn placed_images(&mut self) -> Vec<super::super::split::FooterImage> {
        let placed = self.composer.placed.clone();
        placed
            .into_iter()
            .filter_map(|(uri, x, y, width, height)| {
                Some(super::super::split::FooterImage {
                    picture: self.images.ready(&uri)?,
                    x,
                    y,
                    width,
                    height,
                })
            })
            .collect()
    }

    /// `onRows`: `promptRows + statusRows - 1` (status rows only with the statusline shown).
    fn sync_rows(&mut self) {
        self.composer.placeholder = self
            .composer
            .placeholder(self.state.first, self.settings.mono);
        self.composer.width = self.term_width.saturating_sub(4).max(1);
        self.composer.sync_rows();
        let menu = self.prompt_active() && self.composer.visible();
        self.composer.status_rows = if menu { 0 } else { self.status_rows() };
        let prompt_rows = self.prompt_layout().rows;
        let status = if !self.panel_open() && !menu && !self.inspecting() {
            self.status_rows()
        } else {
            0
        };
        let value = (prompt_rows + status) as i64 - 1;
        let rows = (value.max(TEXTAREA_MIN_ROWS as i64)) as usize;
        if rows != self.rows {
            self.rows = rows;
        }
    }

    /// `applyHeight()`.
    pub fn apply_height(&mut self) {
        self.sync_rows();
        // The subagent and pending-prompt pickers report their rows (`onRows`) as soon as they mount.
        if matches!(
            self.route,
            PromptRoute::SubagentMenu | PromptRoute::QueuedMenu
        ) && let Some(p) = self.panel.as_ref()
        {
            let d = self.panel_data();
            self.subagent_menu_rows = p.reported_rows(&d, self.term_height);
        }
        let panel = footer_panel_layout(self.term_height, panels::PANEL_LIST_ROWS);
        let prompt = footer_prompt_layout(self.term_height, TEXTAREA_MIN_ROWS, 0, 1, false);
        let desired = match &self.view {
            FooterView::Permission(_) => self.base + PERMISSION_ROWS,
            FooterView::Form(_) => self.base + FORM_ROWS,
            FooterView::Prompt => match &self.route {
                PromptRoute::Command
                | PromptRoute::Agent
                | PromptRoute::Model
                | PromptRoute::Variant
                | PromptRoute::Settings => 1 + panel.frame + panel.limit,
                PromptRoute::QueuedMenu | PromptRoute::SubagentMenu => 1 + self.subagent_menu_rows,
                PromptRoute::Subagent(_) => self.base + SUBAGENT_INSPECTOR_ROWS,
                PromptRoute::Composer => prompt.padding * 2 + 1 + self.rows,
            },
        };
        let composer =
            matches!(self.view, FooterView::Prompt) && self.route == PromptRoute::Composer;
        let height = (desired + usize::from(self.startup.is_some()))
            .min(self.term_height.saturating_sub(usize::from(composer)))
            .max(1);
        self.height = height;
    }

    pub fn resize(&mut self, width: usize, height: usize) {
        self.term_width = width;
        self.term_height = height;
        if !self.destroyed {
            self.apply_height();
        }
    }
}
