//! The permission blocker body (`footer.permission.tsx`): options, keys, and rendering.

use crate::keymap::Stroke;
use crate::mini::permission_shared::{
    PermOption, PermissionBodyState, PermissionReply, Stage, create_permission_body_state,
    permission_cancel, permission_escape, permission_options, permission_reject, permission_run,
    permission_shift,
};
use crate::mini::textarea::TextArea;
use crate::mini::types::MiniPermission;

mod render;

pub struct PermissionBody {
    state: PermissionBodyState,
    scroll: usize,
    reject: TextArea,
}

impl PermissionBody {
    pub fn new(p: &MiniPermission) -> PermissionBody {
        PermissionBody {
            state: create_permission_body_state(&p.request.id, &p.request.session_id),
            scroll: 0,
            reject: TextArea::new(),
        }
    }

    pub fn request_id(&self) -> &str {
        &self.state.request_id
    }

    fn options(&self, p: &MiniPermission) -> Vec<PermOption> {
        permission_options(self.state.stage)
            .into_iter()
            .filter(|o| {
                *o != PermOption::Always || p.request.save.as_ref().is_some_and(|s| !s.is_empty())
            })
            .collect()
    }

    fn compact(width: usize, height: usize) -> bool {
        width < 56 || height < 12
    }

    /// Keyboard handling; a reply to send when the user confirmed.
    pub fn key(
        &mut self,
        s: &Stroke,
        p: &MiniPermission,
        _directory: Option<&str>,
        _mono: bool,
        _width: usize,
        _height: usize,
    ) -> Option<PermissionReply> {
        let name = s.name.as_str();
        if self.state.stage == Stage::Reject {
            if name == "escape" {
                self.state = permission_cancel(&self.state);
                return None;
            }
            if name == "return" && !s.shift && !s.meta && !s.ctrl {
                if let Some(r) = permission_reject(&self.state, &p.request.id) {
                    self.state.submitting = true;
                    return Some(r);
                }
                return None;
            }
            if self.state.submitting {
                return None;
            }
            let before = self.reject.plain_text().to_string();
            if let Some(c) = s.is_char() {
                self.reject.insert_text(&c.to_string());
            } else {
                match name {
                    "backspace" => self.reject.delete_char_backward(),
                    "delete" => self.reject.delete_char(),
                    "left" => self.reject.move_left(),
                    "right" => self.reject.move_right(),
                    "home" => self.reject.line_home(),
                    "end" => self.reject.line_end(),
                    _ if s.ctrl && name == "a" => self.reject.line_home(),
                    _ if s.ctrl && name == "e" => self.reject.line_end(),
                    _ if s.ctrl && name == "w" => self.reject.delete_word_backward(),
                    _ if s.ctrl && name == "u" => self.reject.delete_to_line_start(),
                    _ if s.ctrl && name == "k" => self.reject.delete_to_line_end(),
                    _ if name == "return" || (s.ctrl && name == "j") => self.reject.newline(),
                    _ => {}
                }
            }
            if self.reject.plain_text() != before {
                self.state.message = self.reject.plain_text().to_string();
            }
            return None;
        }
        if name == "pageup" || name == "pagedown" {
            if name == "pageup" {
                self.scroll = self.scroll.saturating_sub(4);
            } else {
                self.scroll += 4;
            }
            return None;
        }
        if self.state.submitting {
            return None;
        }
        let opts = self.options(p);
        match name {
            "tab" => {
                self.state = permission_shift(&self.state, if s.shift { -1 } else { 1 }, &opts)
            }
            "left" | "h" => self.state = permission_shift(&self.state, -1, &opts),
            "right" | "l" => self.state = permission_shift(&self.state, 1, &opts),
            "return" => {
                let step = permission_run(&self.state, &p.request.id, self.state.selected);
                self.state = step.state;
                if step.reply.is_some() {
                    self.state.submitting = true;
                }
                if self.state.stage == Stage::Reject {
                    self.reject.set_text(&self.state.message);
                }
                return step.reply;
            }
            "escape" => {
                self.state = permission_escape(&self.state);
                if self.state.stage == Stage::Reject {
                    self.reject.set_text(&self.state.message);
                }
            }
            _ => {}
        }
        None
    }

    pub fn paste(&mut self, text: &str) {
        if self.state.stage == Stage::Reject {
            self.reject.insert_text(text);
            self.state.message = self.reject.plain_text().to_string();
        }
    }

    pub fn reply_failed(&mut self) {
        self.state.submitting = false;
    }
}
