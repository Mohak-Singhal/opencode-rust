//! Key and paste handling for every dialog body.

use super::bodies::{ExportOptions, PromptDialog, TextDialog};
use super::select::Select;
use super::{Body, Dialog, Outcome};
use crate::keymap::{Keybinds, Match, Stroke};

fn char_of(s: &Stroke) -> Option<char> {
    s.is_char()
}

/// Handle a key for the top dialog. Unhandled keys return `Outcome::None`.
pub fn handle_key(d: &mut Dialog, s: &Stroke, kb: &Keybinds) -> Outcome {
    let name = s.name.as_str();
    match &mut d.body {
        Body::Select(sel) => select_key(sel, s, kb),
        Body::Alert { .. } | Body::Help => {
            if name == "return" || name == "escape" {
                return Outcome::Close;
            }
            if name == "c" && s.ctrl {
                return Outcome::Close;
            }
            Outcome::Handled
        }
        Body::Confirm { confirm, .. } => match name {
            "left" | "right" | "tab" => {
                *confirm = !*confirm;
                Outcome::Handled
            }
            "return" => Outcome::Confirm(*confirm),
            "escape" => Outcome::Close,
            "c" if s.ctrl => Outcome::Close,
            _ => Outcome::Handled,
        },
        Body::Prompt(p) => prompt_key(p, s, kb),
        Body::Export(e) => export_key(e, s),
        Body::GoUpsell(g) => match super::super::go_upsell::handle_key(g, s) {
            super::super::go_upsell::Key::Close => Outcome::Close,
            super::super::go_upsell::Key::Run(action) => Outcome::Action(action.to_string(), None),
            super::super::go_upsell::Key::None => Outcome::Handled,
        },
        Body::Choice(c) => match c.handle_key(s, kb) {
            super::super::choice::ChoiceKey::Close => Outcome::Close,
            super::super::choice::ChoiceKey::Submit(v) => {
                Outcome::Submit(serde_json::to_string(&v).unwrap_or_default())
            }
            super::super::choice::ChoiceKey::None => Outcome::Handled,
        },
        // `Keymap.createLayer({ mode: "modal", commands: [left, right] })`.
        Body::Image(p) => match name {
            "escape" => Outcome::Close,
            "c" if s.ctrl => Outcome::Close,
            "left" if !s.ctrl && !s.meta => {
                p.step(-1);
                Outcome::Handled
            }
            "right" if !s.ctrl && !s.meta => {
                p.step(1);
                Outcome::Handled
            }
            _ => Outcome::Handled,
        },
        Body::Media(v) => match name {
            "escape" | "q" => Outcome::Close,
            "[" | "pageup" => {
                v.step(-1);
                Outcome::Handled
            }
            "]" | "pagedown" => {
                v.step(1);
                Outcome::Handled
            }
            // Upstream viewer keys: plain arrows always step items; shift+arrows
            // pan a zoomed image or seek/volume (`arrow()`); `l` loops.
            "l" => {
                v.looping = !v.looping;
                Outcome::Handled
            }
            "left" if s.shift => {
                if v.current_is_image() && v.zoom > 1 {
                    v.pan(-8, 0);
                    Outcome::Handled
                } else if v.current_is_video() {
                    Outcome::Key("seek-back".into())
                } else {
                    Outcome::Handled
                }
            }
            "right" if s.shift => {
                if v.current_is_image() && v.zoom > 1 {
                    v.pan(8, 0);
                    Outcome::Handled
                } else if v.current_is_video() {
                    Outcome::Key("seek-forward".into())
                } else {
                    Outcome::Handled
                }
            }
            "left" => {
                v.step(-1);
                Outcome::Handled
            }
            "right" => {
                v.step(1);
                Outcome::Handled
            }
            "up" => {
                if v.current_is_image() && v.zoom > 1 {
                    v.pan(0, -8);
                } else if v.current_is_video() {
                    v.change_volume(1);
                }
                Outcome::Handled
            }
            "down" => {
                if v.current_is_image() && v.zoom > 1 {
                    v.pan(0, 8);
                } else if v.current_is_video() {
                    v.change_volume(-1);
                }
                Outcome::Handled
            }
            "space" => {
                v.toggle_play();
                Outcome::Handled
            }
            "," => {
                v.step_frame(-1);
                Outcome::Handled
            }
            "." => {
                v.step_frame(1);
                Outcome::Handled
            }
            digit
                if digit.len() == 1
                    && digit.as_bytes()[0].is_ascii_digit()
                    && v.current_is_video() =>
            {
                v.jump_percent(digit.parse::<u8>().unwrap_or(0) * 10);
                Outcome::Handled
            }
            "m" => {
                v.muted = !v.muted;
                Outcome::Handled
            }
            "s" => {
                v.stop();
                Outcome::Handled
            }
            "p" => {
                v.toggle_pip();
                Outcome::Close
            }
            "+" | "=" => {
                v.zoom(1);
                Outcome::Handled
            }
            "-" => {
                v.zoom(-1);
                Outcome::Handled
            }
            "f" => {
                v.cycle_view();
                Outcome::Handled
            }
            "r" => {
                v.reset_view();
                Outcome::Handled
            }
            "i" => {
                v.show_info = !v.show_info;
                Outcome::Handled
            }
            "?" => {
                v.show_keys = !v.show_keys;
                Outcome::Handled
            }
            "c" => Outcome::Key("copy-media-path".into()),
            _ => Outcome::Handled,
        },
        Body::Text(td)
            if td.buttons.is_some() && matches!(name, "left" | "right" | "tab" | "return") =>
        {
            let b = td
                .buttons
                .as_mut()
                .expect("match guard checked buttons is Some");
            match name {
                "return" => return Outcome::Key(format!("button:{}", b.active)),
                "left" => b.step(-1),
                "tab" if s.shift => b.step(-1),
                _ => b.step(1),
            }
            Outcome::Handled
        }
        Body::Text(td) => text_key(td, s),
    }
}

/// Whether the stroke alone fully matches command `id`.
fn is_cmd(kb: &Keybinds, s: &Stroke, id: &str) -> bool {
    kb.match_command(id, std::slice::from_ref(s)) == Match::Full
}

fn select_key(sel: &mut Select, s: &Stroke, kb: &Keybinds) -> Outcome {
    let is = |id: &str| is_cmd(kb, s, id);
    let name = s.name.as_str();
    if name == "escape" && !s.ctrl {
        return if sel.can_back {
            Outcome::Back
        } else {
            Outcome::Close
        };
    }
    if name == "c" && s.ctrl {
        if !sel.filter.is_empty() {
            sel.set_filter(String::new());
            return Outcome::Filter(String::new());
        }
        return Outcome::Close;
    }
    if sel.locked {
        return Outcome::Handled;
    }
    // Footer action keys.
    for a in sel.actions.clone() {
        if sel.action_disabled(&a) || (a.hidden && !a.id.starts_with("key:")) {
            continue;
        }
        let hit = match a.id.strip_prefix("key:") {
            Some(k) => crate::keymap::parse_sequence(k)
                .ok()
                .is_some_and(|seq| seq.len() == 1 && seq[0].matches(s)),
            None => is(&a.id),
        };
        if hit {
            return Outcome::Action(a.id.clone(), sel.selected_value());
        }
    }
    let moved = |sel: &mut Select| {
        sel.selected_value()
            .map(Outcome::Moved)
            .unwrap_or(Outcome::Handled)
    };
    if is("dialog.select.prev") {
        sel.move_by(-1);
        return moved(sel);
    }
    if is("dialog.select.next") {
        sel.move_by(1);
        return moved(sel);
    }
    if is("dialog.select.page_up") {
        sel.move_by(-10);
        return moved(sel);
    }
    if is("dialog.select.page_down") {
        sel.move_by(10);
        return moved(sel);
    }
    if is("dialog.select.home") {
        sel.move_to(0);
        return moved(sel);
    }
    if is("dialog.select.end") {
        sel.move_to(usize::MAX);
        return moved(sel);
    }
    if is("dialog.select.submit") {
        return match sel.selected_value() {
            Some(v) => Outcome::Select(v),
            None => Outcome::Handled,
        };
    }
    if sel.render_filter {
        if name == "backspace" && !s.ctrl {
            let mut f = sel.filter.clone();
            f.pop();
            sel.set_filter(f.clone());
            return Outcome::Filter(f);
        }
        if let Some(c) = char_of(s) {
            let f = format!("{}{c}", sel.filter);
            sel.set_filter(f.clone());
            return Outcome::Filter(f);
        }
    }
    Outcome::None
}

fn prompt_key(p: &mut PromptDialog, s: &Stroke, kb: &Keybinds) -> Outcome {
    let name = s.name.as_str();
    if p.busy.is_some() {
        return Outcome::Handled;
    }
    if is_cmd(kb, s, "dialog.prompt.submit") {
        return Outcome::Submit(p.value.clone());
    }
    for (_, id) in p.actions.clone() {
        if is_cmd(kb, s, &id) {
            return Outcome::Action(id, Some(p.value.clone()));
        }
    }
    match name {
        "escape" => Outcome::Back,
        "c" if s.ctrl => {
            if p.value.is_empty() {
                Outcome::Close
            } else {
                p.value.clear();
                p.cursor = 0;
                Outcome::Handled
            }
        }
        _ => prompt_edit_key(p, s),
    }
}

/// Cursor movement and editing keys of a prompt's text input.
fn prompt_edit_key(p: &mut PromptDialog, s: &Stroke) -> Outcome {
    match s.name.as_str() {
        "backspace" => {
            if p.cursor > 0 {
                let prev = p.value[..p.cursor]
                    .char_indices()
                    .last()
                    .map(|(i, _)| i)
                    .unwrap_or(0);
                p.value.replace_range(prev..p.cursor, "");
                p.cursor = prev;
            }
            Outcome::Handled
        }
        "delete" => {
            if p.cursor < p.value.len() {
                let next = p.value[p.cursor..]
                    .char_indices()
                    .nth(1)
                    .map(|(i, _)| p.cursor + i)
                    .unwrap_or(p.value.len());
                p.value.replace_range(p.cursor..next, "");
            }
            Outcome::Handled
        }
        "left" => {
            p.cursor = p.value[..p.cursor]
                .char_indices()
                .last()
                .map(|(i, _)| i)
                .unwrap_or(0);
            Outcome::Handled
        }
        "right" => {
            p.cursor = p.value[p.cursor..]
                .char_indices()
                .nth(1)
                .map(|(i, _)| p.cursor + i)
                .unwrap_or(p.value.len());
            Outcome::Handled
        }
        // Text inputs alias keypad keys to their base keys, like OpenTUI's editor.
        "home" | "kphome" => {
            p.cursor = 0;
            Outcome::Handled
        }
        "end" | "kpend" => {
            p.cursor = p.value.len();
            Outcome::Handled
        }
        "a" if s.ctrl => {
            p.cursor = 0;
            Outcome::Handled
        }
        "e" if s.ctrl => {
            p.cursor = p.value.len();
            Outcome::Handled
        }
        "u" if s.ctrl => {
            p.value.replace_range(..p.cursor, "");
            p.cursor = 0;
            Outcome::Handled
        }
        "k" if s.ctrl => {
            p.value.truncate(p.cursor);
            Outcome::Handled
        }
        _ => {
            if let Some(c) = char_of(s) {
                p.value.insert(p.cursor, c);
                p.cursor += c.len_utf8();
                return Outcome::Handled;
            }
            Outcome::None
        }
    }
}

fn export_key(e: &mut ExportOptions, s: &Stroke) -> Outcome {
    match s.name.as_str() {
        "tab" => {
            let n = e.order().len();
            e.focus = if s.shift {
                (e.focus + n - 1) % n
            } else {
                (e.focus + 1) % n
            };
            Outcome::Handled
        }
        "return" => {
            match e.focused() {
                "markdown" => e.json = false,
                "json" => {
                    e.json = true;
                    e.focus = 1;
                }
                "thinking" => e.thinking = !e.thinking,
                "tools" => e.tools = !e.tools,
                "sanitize" => e.sanitize = !e.sanitize,
                other => return Outcome::Action(other.to_string(), None),
            }
            Outcome::Handled
        }
        "escape" => Outcome::Close,
        "c" if s.ctrl => Outcome::Close,
        _ => Outcome::Handled,
    }
}

/// Scrolling keys of a text dialog (without button handling).
fn text_key(td: &mut TextDialog, s: &Stroke) -> Outcome {
    match s.name.as_str() {
        "escape" => Outcome::Close,
        "c" if s.ctrl => Outcome::Close,
        "up" | "k" if !s.ctrl => {
            td.scroll = td.scroll.saturating_sub(1);
            Outcome::Handled
        }
        "down" | "j" if !s.ctrl => {
            td.scroll += 1;
            Outcome::Handled
        }
        "pageup" => {
            td.scroll = td.scroll.saturating_sub(td.height.unwrap_or(10));
            Outcome::Handled
        }
        "pagedown" => {
            td.scroll += td.height.unwrap_or(10);
            Outcome::Handled
        }
        "home" => {
            td.scroll = 0;
            Outcome::Handled
        }
        "end" => {
            td.scroll = usize::MAX / 2;
            Outcome::Handled
        }
        _ => Outcome::Key(s.name.clone()),
    }
}

/// Insert pasted text into a dialog's input.
pub fn paste(d: &mut Dialog, text: &str) {
    let text = text.replace(['\n', '\r'], " ");
    match &mut d.body {
        Body::Select(s) => {
            let f = format!("{}{text}", s.filter);
            s.set_filter(f);
        }
        Body::Prompt(p) => {
            p.value.insert_str(p.cursor, &text);
            p.cursor += text.len();
        }
        Body::Choice(c) => c.paste(&text),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_ctrl_k_truncates_from_cursor() {
        let mut p = PromptDialog::new("Rename", "Name", "P68_TUI_OK");
        p.cursor = 0;
        let ctrl_k = Stroke::ctrl("k");
        assert!(matches!(prompt_edit_key(&mut p, &ctrl_k), Outcome::Handled));
        assert_eq!(p.value, "");
        assert_eq!(p.cursor, 0);

        p.value = "hello world".into();
        p.cursor = 5;
        assert!(matches!(prompt_edit_key(&mut p, &ctrl_k), Outcome::Handled));
        assert_eq!(p.value, "hello");
        assert_eq!(p.cursor, 5);
    }
}
