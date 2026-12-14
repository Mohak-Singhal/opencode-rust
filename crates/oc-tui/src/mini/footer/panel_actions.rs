//! Panel data and panel selection actions.

use super::{Footer, FooterAction};
use crate::mini::mono::mono_shortcut;
use crate::mini::panels::{PanelAction, PanelData};
use crate::mini::prompt::Composer;
use crate::mini::types::{Delivery, PromptRoute, QueuedPromptAction};

impl Footer {
    pub(super) fn panel_data(&self) -> PanelData {
        PanelData {
            subagents: self.subagent.tabs.clone(),
            queued: self.queued.clone(),
            variants: self.variants.clone(),
            variant_cycle: mono_shortcut(
                &self.keys.shortcut_all("variant.cycle"),
                self.settings.mono,
            ),
            clear_shortcut: self.shortcut("app.clear"),
            agents: self.agents.clone(),
            current_agent: self.current_agent_id(),
            providers: self.providers.clone(),
            current_model: self.current_model.clone(),
            current_variant: self.current_variant.clone(),
            settings: self.settings.clone(),
            current_subagent: match &self.route {
                PromptRoute::Subagent(id) => Some(id.clone()),
                _ => None,
            },
            undo_shortcut: self.shortcut("queued_prompt.undo"),
            delete_shortcut: self.shortcut("queued_prompt.delete"),
        }
    }

    pub(super) fn panel_select(&mut self, action: PanelAction) {
        match action {
            PanelAction::Agent => self.open_route(PromptRoute::Agent),
            PanelAction::Model => self.open_route(PromptRoute::Model),
            PanelAction::Editor => {
                self.close_panel();
                self.with_composer(|c, f| c.open_editor(f, None));
            }
            PanelAction::Subagent => {
                if !self.subagent.tabs.is_empty() {
                    self.open_route(PromptRoute::SubagentMenu);
                }
            }
            PanelAction::Queued => {
                if !self.queued.is_empty() {
                    self.open_route(PromptRoute::QueuedMenu);
                }
            }
            PanelAction::VariantList => self.open_route(PromptRoute::Variant),
            PanelAction::Settings => self.open_route(PromptRoute::Settings),
            PanelAction::VariantCycle => {
                self.actions.push(FooterAction::CycleVariant);
                self.close_panel();
            }
            PanelAction::Status => {
                let s = self.footer_status();
                self.set_notice(s);
                self.close_panel();
            }
            PanelAction::Slash(name) => {
                let w = self.term_width;
                self.with_composer(|c, f| c.submit_text(f, w, &format!("/{name}")));
                self.close_panel();
            }
            PanelAction::Clear => {
                self.close_panel();
                self.actions.push(FooterAction::ClearScreen);
            }
            PanelAction::Exit => self.close(),
            PanelAction::PickAgent(a) => {
                self.handle_agent_select(a);
                self.close_panel();
            }
            PanelAction::PickModel(m) => {
                self.handle_model_select(m);
                self.close_panel();
            }
            PanelAction::PickVariant(v) => {
                if !self.is_closed() {
                    self.actions.push(FooterAction::VariantSelect(v));
                }
                self.close_panel();
            }
            PanelAction::PickSubagent(id) => self.open_tab(id),
            PanelAction::PickQueued(q) => {
                let action = if q.delivery == Delivery::Queue {
                    QueuedPromptAction::Steer
                } else {
                    QueuedPromptAction::Queue
                };
                self.actions
                    .push(FooterAction::QueuedAction(action, q.message_id));
                self.close_panel();
            }
            PanelAction::Setting(_) => {}
        }
    }

    pub(super) fn with_composer(&mut self, f: impl FnOnce(&mut Composer, &mut Footer)) {
        let mut c = std::mem::take(&mut self.composer);
        f(&mut c, self);
        self.composer = c;
    }
}
