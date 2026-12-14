//! Permission prompt interaction (spec §2.8).

use crate::api::types::PermissionRequest;
use crate::app::{App, PermissionUi};
use crate::keymap::{Match, Stroke};

impl App {
    pub(super) fn permission_key(&mut self, s: &Stroke) -> bool {
        let Some(req) = self.active_permission() else {
            return false;
        };
        let ui = self.permission_ui.get_or_insert_with(|| PermissionUi {
            id: req.id.clone(),
            ..Default::default()
        });
        if ui.id != req.id {
            *ui = PermissionUi {
                id: req.id.clone(),
                ..Default::default()
            };
        }
        let options: Vec<&str> = if req.save.as_ref().is_some_and(|s| !s.is_empty()) {
            vec!["once", "always", "reject"]
        } else {
            vec!["once", "reject"]
        };
        let kb = self.keybinds.clone();
        if ui.rejecting {
            match s.name.as_str() {
                "return" if !s.shift && !s.meta => {
                    let msg = ui.reject_text.trim().to_string();
                    self.reply_permission(
                        &req,
                        "reject",
                        if msg.is_empty() { None } else { Some(msg) },
                    );
                }
                "escape" => ui.rejecting = false,
                "c" if s.ctrl => {
                    if ui.reject_text.is_empty() {
                        ui.rejecting = false;
                    } else {
                        ui.reject_text.clear();
                    }
                }
                "backspace" => {
                    ui.reject_text.pop();
                }
                _ => {
                    if let Some(c) = s.is_char() {
                        ui.reject_text.push(c);
                    }
                }
            }
            return true;
        }
        let n = options.len();
        match s.name.as_str() {
            "left" | "h" if !s.ctrl => ui.selected = (ui.selected + n - 1) % n,
            "right" | "l" if !s.ctrl => ui.selected = (ui.selected + 1) % n,
            "return" => {
                let choice = options[ui.selected.min(n - 1)];
                self.permission_choose(&req, choice);
            }
            _ if kb.match_command("permission.prompt.fullscreen", std::slice::from_ref(s))
                == Match::Full =>
            {
                ui.expanded = !ui.expanded
            }
            _ if s.name == "escape"
                || kb.match_command("app.exit", std::slice::from_ref(s)) == Match::Full =>
            {
                if ui.expanded {
                    ui.expanded = false;
                } else {
                    self.permission_choose(&req, "reject");
                }
            }
            _ => return false,
        }
        true
    }

    pub fn permission_choose(&mut self, req: &PermissionRequest, choice: &str) {
        let child = self
            .store
            .session(&req.session_id)
            .is_some_and(|s| s.parent_id.is_some());
        if choice == "reject" && child {
            if let Some(ui) = self.permission_ui.as_mut() {
                ui.rejecting = true;
            }
            return;
        }
        self.reply_permission(req, choice, None);
    }

    fn reply_permission(
        &mut self,
        req: &PermissionRequest,
        decision: &str,
        message: Option<String>,
    ) {
        let c = self.client.clone();
        let sid = req.session_id.clone();
        let rid = req.id.clone();
        let d = decision.to_string();
        if let Some(list) = self.store.permissions.get_mut(&sid) {
            list.retain(|p| p.id != rid);
        }
        self.permission_ui = None;
        self.call(
            async move { c.permission_reply(&sid, &rid, &d, message.as_deref()).await },
            |_, _| {},
        );
    }
}
