//! Statusline content: busy/interrupt labels, context usage, cost, and width-fitted sections.

use super::{Footer, format_context_usage, model_status_present};
use crate::mini::cell::Color;
use crate::mini::footer_width::{Action, GroupId, StatusInput, footer_statusline_policy};
use crate::mini::mono::mono_shortcut;
use crate::mini::types::{FooterPhase, SubagentStatus, SubagentTab};
use crate::mini::variant::model_info;
use crate::util::locale::width as sw;

impl Footer {
    pub(super) fn shortcut(&self, id: &str) -> String {
        mono_shortcut(&self.keys.shortcut(id), self.settings.mono)
    }

    pub(super) fn busy(&self) -> bool {
        self.state.phase == FooterPhase::Running
    }

    pub(super) fn status_width(&self) -> usize {
        self.term_width
            .saturating_sub(if self.busy() { 2 } else { 0 })
            .max(1)
    }

    fn interrupt_label(&self) -> Option<String> {
        let k = self.shortcut("session.interrupt");
        if k.is_empty() {
            return None;
        }
        Some(if k == "escape" { "esc".into() } else { k })
    }

    fn context_usage(&self) -> String {
        match &self.state.usage {
            Some(u) if u.tokens > 0.0 => format_context_usage(u.tokens, u.percent),
            _ => String::new(),
        }
    }

    fn cost(&self) -> String {
        match self.state.usage.as_ref().and_then(|u| u.cost) {
            Some(c) if c != 0.0 => super::super::util::money(c),
            _ => String::new(),
        }
    }

    fn takeover(&self) -> bool {
        self.state.exit > 0
            || (self.busy() && self.state.interrupt > 0)
            || !self.state.notice.trim().is_empty()
    }

    fn footer_details(&self) -> bool {
        self.settings.footer && !self.takeover()
    }

    pub(super) fn shell(&self) -> bool {
        self.prompt_active() && self.composer.shell
    }

    fn active_tabs(&self) -> Vec<&SubagentTab> {
        self.subagent
            .tabs
            .iter()
            .filter(|t| t.status == SubagentStatus::Running)
            .collect()
    }

    fn status_text(&self) -> String {
        let exiting = self.state.exit > 0;
        let armed = self.state.interrupt > 0;
        if exiting || (self.busy() && armed) {
            let key = if exiting {
                Some(self.shortcut("prompt.clear")).filter(|k| !k.is_empty())
            } else {
                self.interrupt_label()
            };
            let action = if exiting { "exit" } else { "stop" };
            let Some(key) = key else {
                return if exiting {
                    "Exit pending"
                } else {
                    "Stop pending"
                }
                .into();
            };
            let verb = if exiting { "exit" } else { "interrupt" };
            let phrases = [
                format!("Press {key} again to {verb}"),
                format!("{key} again to {verb}"),
                format!("{key} again: {action}"),
                format!("{key} {action}"),
            ];
            let w = self.status_width();
            return phrases
                .iter()
                .find(|p| sw(p) <= w)
                .cloned()
                .unwrap_or(phrases[3].clone());
        }
        let notice = self.state.notice.trim();
        if !notice.is_empty() {
            return notice.to_string();
        }
        if !self.footer_details() {
            return if self.shell() {
                "Shell".into()
            } else {
                String::new()
            };
        }
        let status = self.state.status.trim();
        if self.busy() {
            if status == "reconnecting" {
                return "reconnecting".into();
            }
            return match self.interrupt_label() {
                Some(l) => format!("{l} stop"),
                None => "Running".into(),
            };
        }
        if !status.is_empty() {
            return status.to_string();
        }
        if self.shell() {
            "Shell".into()
        } else {
            String::new()
        }
    }

    pub(super) fn status_color(&self) -> Color {
        let t = &self.theme.footer;
        if self.state.exit > 0 {
            return t.error;
        }
        if self.state.interrupt > 0 {
            return t.warning;
        }
        if self.busy()
            || !self.state.notice.trim().is_empty()
            || !self.state.status.trim().is_empty()
        {
            return t.text;
        }
        t.muted
    }

    pub(super) fn status_sections(&self) -> Vec<super::super::footer_width::Group> {
        let details = self.footer_details();
        let prompt = self.prompt_active();
        let shell = self.shell();
        let model = self
            .current_model
            .as_ref()
            .map(|m| model_info(self.providers.as_deref(), m));
        let current = model
            .as_ref()
            .map(|m| m.1.clone())
            .unwrap_or_else(|| self.state.model.trim().to_string());
        let model_status = if !details || !prompt || shell || current.is_empty() {
            None
        } else {
            Some((current.clone(), self.current_variant.clone()))
        };
        let mut work = Vec::new();
        if details && prompt && !shell {
            let q = self.shortcut("session.queued_prompts");
            if !self.queued.is_empty() && !q.is_empty() {
                work.push((
                    GroupId::Queued,
                    Action {
                        key: q,
                        label: format!("{} pending", self.queued.len()),
                        expanded: None,
                    },
                ));
            }
            let active = self.active_tabs().len();
            let s = self.shortcut("session.child.first");
            if active > 0 && !s.is_empty() {
                work.push((
                    GroupId::Subagents,
                    Action {
                        key: s,
                        label: format!("{active} sub"),
                        expanded: Some(format!(
                            "{active} subagent{}",
                            if active == 1 { "" } else { "s" }
                        )),
                    },
                ));
            }
        }
        let command = self.shortcut("command.palette.show");
        let menu = if !prompt || self.takeover() || shell || command.is_empty() {
            None
        } else {
            Some(Action {
                key: command,
                label: "menu".into(),
                expanded: None,
            })
        };
        let usage = self.context_usage();
        let input = StatusInput {
            width: self.term_width,
            mono: self.settings.mono,
            status: Some((
                self.status_text(),
                if details && self.busy() {
                    self.interrupt_label().map(|l| format!("{l} interrupt"))
                } else {
                    None
                },
            )),
            escape: if shell && !self.takeover() {
                Some(Action {
                    key: "esc".into(),
                    label: "normal".into(),
                    expanded: None,
                })
            } else {
                None
            },
            work,
            model: model_status,
            agent: if !details || !prompt || shell {
                None
            } else {
                Some(self.current_agent())
            },
            context: if details && !usage.is_empty() {
                Some((
                    match self.state.usage.as_ref().and_then(|u| u.percent) {
                        None => usage.clone(),
                        Some(p) => format!("{p}% ctx"),
                    },
                    usage.clone(),
                ))
            } else {
                None
            },
            cost: if details {
                Some(self.cost()).filter(|c| !c.is_empty())
            } else {
                None
            },
            provider: if model_status_present(details, prompt, shell, &current) {
                model.as_ref().map(|m| m.0.clone())
            } else {
                None
            },
            menu,
            spinner: if self.busy() {
                Some(if self.settings.mono {
                    "*".into()
                } else {
                    "\u{25aa}".into()
                })
            } else {
                None
            },
        };
        footer_statusline_policy(&input)
            .groups
            .into_iter()
            .filter(|g| g.id != GroupId::Spinner)
            .collect()
    }

    /// The status text for "Show status" (`footerStatus()`).
    pub(super) fn footer_status(&self) -> String {
        let current = self
            .current_model
            .as_ref()
            .map(|m| model_info(self.providers.as_deref(), m).1)
            .unwrap_or_else(|| self.state.model.trim().to_string());
        let mut details = vec![
            if self.busy() {
                "running".to_string()
            } else {
                "idle".into()
            },
            format!("agent {}", self.current_agent()),
        ];
        if !current.is_empty() {
            details.push(match &self.current_variant {
                Some(v) => format!("{current} {v}"),
                None => current,
            });
        }
        let usage = self.context_usage();
        if !usage.is_empty() {
            details.push(usage);
        }
        let cost = self.cost();
        if !cost.is_empty() {
            details.push(cost);
        }
        if !self.queued.is_empty() {
            details.push(format!("{} pending", self.queued.len()));
        }
        let active = self.active_tabs().len();
        if active > 0 {
            details.push(format!(
                "{active} subagent{}",
                if active == 1 { "" } else { "s" }
            ));
        }
        details.join(if self.settings.mono { " - " } else { " · " })
    }
}
