//! Markdown → styled lines (stands in for OpenTUI's `<markdown>` renderable).
//! `conceal` hides inline markers (`**`, backticks, `#`) as in `session.markdown = "rendered"`.

mod diagram;
mod inline;
mod render;
mod table;
#[cfg(test)]
mod tests;

pub use inline::{bare_urls, split_math_segments};
pub use render::render;

use crate::theme::{SyntaxStyle, Theme};
use std::cell::RefCell;

pub struct MdOpts<'a> {
    pub theme: &'a Theme,
    pub syntax: &'a SyntaxStyle,
    pub conceal: bool,
    /// Base foreground (`markdown.text`, or `text.muted` for thinking).
    pub fg: crate::theme::Rgba,
    /// Force every style's fg to `fg` (thinking blocks).
    pub mono: bool,
    /// Show session IDs as links (`useSessionLinks`).
    pub links: Option<&'a SessionLinks<'a>>,
}

/// `useSessionLinks` (`ui/session-link.ts`): session IDs in prose show as links titled after their
/// sessions (`@<label>` when markers are concealed, the ID itself otherwise) and open them on click.
/// `label` answers `None` for IDs that stay plain (the current session, archived sessions and ones
/// that are not loaded). Every ID a render mentions is recorded with the label it got, so a cache
/// can re-render only what mentions a session whose label changed.
pub struct SessionLinks<'a> {
    label: &'a dyn Fn(&str) -> Option<String>,
    used: RefCell<Vec<(String, Option<String>)>>,
}

impl<'a> SessionLinks<'a> {
    pub fn new(label: &'a dyn Fn(&str) -> Option<String>) -> Self {
        SessionLinks {
            label,
            used: RefCell::new(Vec::new()),
        }
    }

    pub fn label(&self, id: &str) -> Option<String> {
        let label = (self.label)(id);
        let mut used = self.used.borrow_mut();
        if !used.iter().any(|(u, _)| u == id) {
            used.push((id.to_string(), label.clone()));
        }
        label
    }

    /// The IDs mentioned so far, each with the label it showed (`None`: plain), in first-seen order.
    pub fn take(&self) -> Vec<(String, Option<String>)> {
        std::mem::take(&mut *self.used.borrow_mut())
    }
}
