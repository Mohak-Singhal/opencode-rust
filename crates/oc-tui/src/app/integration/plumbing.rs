//! Flow plumbing: showing flow dialogs, tracking the live top dialog, reconciling with catalog changes, and auto-connect.

use super::{
    Ctx, Live, PURPOSE, Step, connect_methods, credential_connections, listed_integrations, s,
};
use crate::app::App;
use crate::ui::dialog::{Dialog, Select};
use serde_json::json;

impl App {
    pub(super) fn integration_show(&mut self, ctx: Ctx, step: Step, mut d: Dialog) -> u64 {
        let token = self.integration.next;
        self.integration.next += 1;
        d.purpose = PURPOSE.into();
        d.data = json!({ "flow": token });
        self.integration.live.push(Live { token, ctx, step });
        self.open_dialog(d);
        token
    }

    pub(super) fn integration_shown(&self, token: u64) -> bool {
        self.dialogs.iter().any(|d| {
            d.purpose == PURPOSE && d.data.get("flow").and_then(|f| f.as_u64()) == Some(token)
        })
    }

    pub(super) fn integration_top(&self) -> Option<u64> {
        self.dialogs
            .last()
            .filter(|d| d.purpose == PURPOSE)
            .and_then(|d| d.data.get("flow").and_then(|f| f.as_u64()))
    }

    /// The step of the top integration dialog (tests).
    #[cfg(test)]
    pub fn integration_top_step(&self) -> Option<&'static str> {
        let token = self.integration_top()?;
        self.integration
            .live
            .iter()
            .find(|l| l.token == token)
            .map(|l| match l.step {
                Step::List { .. } => "list",
                Step::Manage { .. } => "manage",
                Step::Methods => "methods",
                Step::Rename { .. } => "rename",
                Step::Form(_) => "form",
                Step::Key { .. } => "key",
                Step::Waiting => "waiting",
                Step::OAuthAuto { .. } => "auto",
                Step::OAuthCode { .. } => "code",
                Step::CommandStarting => "command-starting",
                Step::CommandPending { .. } => "command",
            })
    }

    pub(super) fn live(&mut self, token: u64) -> Option<&mut Live> {
        self.integration.live.iter_mut().find(|l| l.token == token)
    }

    pub(super) fn top_dialog(&mut self, token: u64) -> Option<&mut Dialog> {
        self.dialogs.iter_mut().rev().find(|d| {
            d.purpose == PURPOSE && d.data.get("flow").and_then(|f| f.as_u64()) == Some(token)
        })
    }

    /// `onCleanup` of the steps whose dialog left the stack: cancel unsettled attempts.
    pub fn integration_reconcile(&mut self) {
        if self.integration.live.is_empty() {
            return;
        }
        let shown: Vec<u64> = self
            .dialogs
            .iter()
            .filter(|d| d.purpose == PURPOSE)
            .filter_map(|d| d.data.get("flow").and_then(|f| f.as_u64()))
            .collect();
        let (keep, gone): (Vec<Live>, Vec<Live>) = std::mem::take(&mut self.integration.live)
            .into_iter()
            .partition(|l| shown.contains(&l.token));
        self.integration.live = keep;
        for l in gone {
            let dir = l.ctx.dir.clone();
            let c = self.client.clone();
            match l.step {
                Step::OAuthAuto {
                    integration,
                    attempt,
                    settled: false,
                }
                | Step::OAuthCode {
                    integration,
                    attempt,
                    settled: false,
                } => {
                    let (id, attempt) = (
                        s(&integration, "id").to_string(),
                        s(&attempt, "attemptID").to_string(),
                    );
                    self.spawn(
                        async move { c.integration_oauth_cancel(&id, &attempt, Some(&dir)).await },
                        |_, _| {},
                    );
                }
                Step::CommandPending {
                    integration,
                    attempt,
                    settled: false,
                } => {
                    let (id, attempt) = (
                        s(&integration, "id").to_string(),
                        s(&attempt, "attemptID").to_string(),
                    );
                    self.spawn(
                        async move {
                            c.integration_command_cancel(&id, &attempt, Some(&dir))
                                .await
                        },
                        |_, _| {},
                    );
                }
                _ => {}
            }
        }
    }

    /// The location's integrations changed: refresh an open list or account manager.
    pub fn integration_catalog_changed(&mut self, dir: &str) {
        let Some(token) = self.integration_top() else {
            return;
        };
        let Some(live) = self
            .integration
            .live
            .iter()
            .find(|l| l.token == token)
            .cloned()
        else {
            return;
        };
        if live.ctx.dir != dir {
            return;
        }
        match &live.step {
            Step::List { only, auto } => {
                if *auto && self.integration_auto_connect() {
                    return;
                }
                let fresh = self.integration_list_select(&live.ctx, only.as_deref());
                self.integration_refresh_select(token, fresh);
            }
            Step::Manage {
                integration,
                methods,
                deleting,
                selected,
            } => {
                let fresh = self.manage_select(
                    &live.ctx,
                    integration,
                    methods,
                    deleting.as_deref(),
                    selected.as_deref(),
                );
                self.integration_refresh_select(token, fresh);
            }
            _ => {}
        }
    }

    /// Swap a select's options in place, keeping the filter and the selected value (`preserveSelection`).
    pub(super) fn integration_refresh_select(&mut self, token: u64, fresh: Select) {
        let Some(sel) = self.top_dialog(token).and_then(|d| d.sel()) else {
            return;
        };
        let value = sel.selected_value();
        let (filter, scroll, index) = (sel.filter.clone(), sel.scroll, sel.selected);
        *sel = fresh;
        sel.filter = filter;
        sel.scroll = scroll;
        let visible = sel.visible();
        sel.selected = value
            .and_then(|v| visible.iter().position(|i| sel.options[*i].value == v))
            .unwrap_or_else(|| index.min(visible.len().saturating_sub(1)));
        self.dirty = true;
    }

    /// `autoConnect`: go straight to the only listed integration's accounts or methods.
    pub(super) fn integration_auto_connect(&mut self) -> bool {
        let Some(token) = self.integration_top() else {
            return false;
        };
        let Some(Live {
            ctx,
            step: Step::List { only, auto: true },
            ..
        }) = self
            .integration
            .live
            .iter()
            .find(|l| l.token == token)
            .cloned()
        else {
            return false;
        };
        let list = listed_integrations(&self.integrations_at(&ctx.dir), only.as_deref());
        let Some(integration) = list.into_iter().next() else {
            return false;
        };
        let methods = connect_methods(&integration);
        if !credential_connections(&integration).is_empty() {
            self.manage_connections(ctx, integration, methods);
        } else {
            self.select_method(ctx, integration, methods);
        }
        true
    }
}
