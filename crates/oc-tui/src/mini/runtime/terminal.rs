//! Terminal events: input, resize replay, and the external editor.

use super::{HydrateMode, Msg, RESIZE_DELAY, Runtime};
use crate::keymap;
use crossterm::event::{
    Event as CEvent, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use std::io::Write;
use std::time::Instant;

impl Runtime {
    pub(super) fn on_terminal(&mut self, ev: CEvent) {
        let now = Instant::now();
        match ev {
            CEvent::Key(k) => {
                if let Some(s) = keymap::stroke_from_event(&k) {
                    self.footer.key(s, now);
                }
            }
            CEvent::Paste(text) => self.footer.paste(&text),
            CEvent::Resize(w, h) => {
                if self.split.has_pending() {
                    let (buf, cursor) = self.footer.render(now);
                    self.split.footer_images.next = self.footer.placed_images();
                    self.split.render(&buf, cursor);
                }
                self.split.resize(w as u32, h as u32);
                self.footer.resize(w as usize, h as usize);
                self.resize_at = Some(now + RESIZE_DELAY);
            }
            _ => {}
        }
    }

    pub(super) fn resize_replay(&mut self) {
        if !self.replay || self.done {
            return;
        }
        let ready = self.transport.as_ref().is_some_and(|t| t.connected) && !self.hydrating;
        if !ready {
            return;
        }
        self.replaying = true;
        self.reset_for_replay();
        if let Some(t) = self.transport.as_mut() {
            t.reset_projection();
        }
        self.hydrate(HydrateMode::Resize);
    }

    pub(super) fn open_editor(&mut self, value: String) {
        let mut out = std::io::stdout();
        let _ = out.write_all(b"\x1b[?2004l\x1b[?25h");
        let _ = out.flush();
        if self.kitty {
            let _ = execute!(out, PopKeyboardEnhancementFlags);
        }
        let _ = disable_raw_mode();
        let result = (|| -> Result<Option<String>, ()> {
            let cmd = std::env::var("VISUAL")
                .ok()
                .filter(|v| !v.is_empty())
                .or_else(|| std::env::var("EDITOR").ok().filter(|v| !v.is_empty()))
                .ok_or(())?;
            let path = std::env::temp_dir().join(format!("{}.md", crate::util::locale::now_ms()));
            std::fs::write(&path, &value).map_err(|_| ())?;
            let mut parts = cmd.split(' ').filter(|s| !s.is_empty());
            let program = parts.next().unwrap_or_default().to_string();
            let args: Vec<String> = parts.map(|s| s.to_string()).collect();
            let status = std::process::Command::new(&program)
                .args(&args)
                .arg(&path)
                .current_dir(&self.location)
                .status()
                .map_err(|_| ())?;
            let text = std::fs::read_to_string(&path).ok();
            let _ = std::fs::remove_file(&path);
            if !status.success() {
                return Ok(None);
            }
            Ok(text)
        })();
        let _ = enable_raw_mode();
        let _ = out.write_all(b"\x1b[?2004h");
        if self.kitty {
            let _ = execute!(
                out,
                PushKeyboardEnhancementFlags(
                    KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                        | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
                )
            );
        }
        let _ = out.flush();
        let _ = self.tx.send(Msg::Editor(result));
    }
}
