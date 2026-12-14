//! Dialog host and dialogs (`src/ui/dialog*.tsx`): the shared layout (header, body, footer with
//! `DIALOG_INSET` side padding), the generic fuzzy select list, alert, confirm, help, prompt,
//! export and text dialogs, with the geometry of upstream's legacy (pre "new designs") layout.

use super::text::*;
use crate::keymap::{Keybinds, Match, Stroke};
use crate::theme::{Rgba, Theme};
use crate::util::locale::{self, width as sw};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

mod bodies;
mod footer;
mod keys;
mod lines;
mod render;
mod select;

pub use bodies::{Buttons, ExportOptions, PromptDialog, TextDialog, button_row};
use footer::footer_band;
pub use footer::{Footer, FooterItem, footer_lines};
pub use keys::{handle_key, paste};
use lines::{header, image_lines, pad, select_lines, text_lines};
pub use render::{DialogHit, DialogRender, render};
pub use select::{Action, Item, MinRows, Opt, Select, action_label};

/// Side padding of every dialog (`DIALOG_INSET`).
pub const DIALOG_INSET: usize = 3;
/// List rows reserve a 1-cell gutter for the `●` marker (`DIALOG_LIST_INSET`).
pub const DIALOG_LIST_INSET: usize = DIALOG_INSET + 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    Medium,
    Large,
    XLarge,
}

impl Size {
    pub fn width(&self) -> u16 {
        match self {
            Size::Medium => 60,
            Size::Large => 88,
            Size::XLarge => 116,
        }
    }
}

/// `dialogSelectContentWidth`: scroll padding, row padding, the gutter, title padding, and the gap.
pub fn select_content_width(dialog_width: usize) -> usize {
    dialog_width.saturating_sub(DIALOG_LIST_INSET * 2 + 4)
}

/// `fuzzysort`-like score in 0..=1 (higher is better); `None` if not a subsequence.
pub fn fuzzy(needle: &str, hay: &str) -> Option<f64> {
    if needle.is_empty() {
        return Some(1.0);
    }
    let n = needle.to_lowercase();
    let h = hay.to_lowercase();
    if h.is_empty() {
        return None;
    }
    if h.starts_with(&n) {
        return Some(1.0 - 0.001 * (h.len() - n.len()) as f64 / h.len() as f64);
    }
    if let Some(i) = h.find(&n) {
        let word_start = i == 0 || !h[..i].chars().last().unwrap().is_alphanumeric();
        return Some(if word_start { 0.9 } else { 0.8 } - 0.0001 * i as f64);
    }
    // Subsequence with gap penalty.
    let hc: Vec<char> = h.chars().collect();
    let mut pos = 0;
    let mut gaps = 0usize;
    let mut first = None;
    for c in n.chars() {
        let mut found = false;
        while pos < hc.len() {
            if hc[pos] == c {
                first.get_or_insert(pos);
                found = true;
                pos += 1;
                break;
            }
            if first.is_some() {
                gaps += 1;
            }
            pos += 1;
        }
        if !found {
            return None;
        }
    }
    Some((0.6 - 0.02 * gaps as f64).max(0.05))
}

// ---- footer ----------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum Body {
    Select(Box<Select>),
    Alert {
        title: String,
        message: String,
    },
    Confirm {
        title: String,
        message: String,
        confirm: bool,
    },
    Prompt(PromptDialog),
    Help,
    /// `DialogExportOptions` (legacy layout).
    Export(ExportOptions),
    /// Free-form lines in the shared layout.
    Text(Box<TextDialog>),
    /// The OpenCode Go offer (`DialogGoUpsell`).
    GoUpsell(Box<super::go_upsell::GoUpsell>),
    /// A string form field with options and a typed answer (`StringChoiceField`).
    Choice(Box<super::choice::ChoiceField>),
    /// `DialogImagePreview`: the app draws the image over the blank rows.
    Image(Box<super::images::ImagePreview>),
}

/// One dialog on the host stack.
#[derive(Clone, Debug)]
pub struct Dialog {
    pub body: Body,
    pub size: Size,
    pub centered: bool,
    /// Identifies what the app should do with outcomes.
    pub purpose: String,
    /// Arbitrary purpose payload.
    pub data: serde_json::Value,
}

impl Dialog {
    pub fn select(purpose: &str, s: Select, size: Size) -> Dialog {
        let mut s = s;
        s.focus_current_option();
        Dialog {
            body: Body::Select(Box::new(s)),
            size,
            centered: false,
            purpose: purpose.into(),
            data: serde_json::Value::Null,
        }
    }
    pub fn new(purpose: &str, body: Body) -> Dialog {
        Dialog {
            body,
            size: Size::Medium,
            centered: false,
            purpose: purpose.into(),
            data: serde_json::Value::Null,
        }
    }
    pub fn text(purpose: &str, t: TextDialog) -> Dialog {
        Dialog::new(purpose, Body::Text(Box::new(t)))
    }
    pub fn sel(&mut self) -> Option<&mut Select> {
        match &mut self.body {
            Body::Select(s) => Some(s),
            _ => None,
        }
    }
    pub fn text_body(&mut self) -> Option<&mut TextDialog> {
        match &mut self.body {
            Body::Text(t) => Some(t),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    None,
    Handled,
    Close,
    Back,
    Select(String),
    Moved(String),
    Filter(String),
    Action(String, Option<String>),
    Submit(String),
    Confirm(bool),
    /// An unhandled key on a text dialog (purpose-specific bindings such as `c` to copy).
    Key(String),
}

#[cfg(test)]
mod tests;
