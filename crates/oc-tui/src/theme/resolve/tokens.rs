//! The resolved theme: token groups of text, background, diff, syntax and markdown colors, and `Theme` itself.

use super::Mode;
use crate::theme::color::Rgba;
use crate::theme::v1::STEPS;

#[derive(Clone, Copy, Debug, Default)]
pub struct Stateful {
    pub base: Rgba,
    pub disabled: Rgba,
    pub pressed: Rgba,
    pub focused: Rgba,
    pub selected: Rgba,
    pub hovered: Rgba,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Feedback {
    pub base: Rgba,
    pub muted: Rgba,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FeedbackSet {
    pub error: Feedback,
    pub warning: Feedback,
    pub success: Feedback,
    pub info: Feedback,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Actions {
    pub primary: Stateful,
    pub secondary: Stateful,
    pub destructive: Stateful,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct TextTokens {
    pub base: Rgba,
    pub muted: Rgba,
    /// `text.faint` (2.1): fainter than muted; defaults to it.
    pub faint: Rgba,
    pub action: Actions,
    pub formfield: Stateful,
    pub feedback: FeedbackSet,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Raised {
    pub base: Rgba,
    pub high: Rgba,
    pub max: Rgba,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct BgFeedback {
    pub error: Rgba,
    pub warning: Rgba,
    pub success: Rgba,
    pub info: Rgba,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct BackgroundTokens {
    pub base: Rgba,
    pub raised: Raised,
    pub action: Actions,
    pub formfield: Stateful,
    pub feedback: BgFeedback,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct DiffTokens {
    pub text_added: Rgba,
    pub text_removed: Rgba,
    pub text_context: Rgba,
    pub text_hunk_header: Rgba,
    pub bg_added: Rgba,
    pub bg_removed: Rgba,
    pub bg_context: Rgba,
    pub highlight_added: Rgba,
    pub highlight_removed: Rgba,
    pub line_number_text: Rgba,
    pub line_number_bg_added: Rgba,
    pub line_number_bg_removed: Rgba,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SyntaxTokens {
    pub comment: Rgba,
    pub keyword: Rgba,
    pub function: Rgba,
    pub variable: Rgba,
    pub string: Rgba,
    pub number: Rgba,
    pub type_: Rgba,
    pub operator: Rgba,
    pub punctuation: Rgba,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MarkdownTokens {
    pub text: Rgba,
    pub heading: Rgba,
    pub link: Rgba,
    pub link_text: Rgba,
    pub code: Rgba,
    pub block_quote: Rgba,
    pub emphasis: Rgba,
    pub strong: Rgba,
    pub horizontal_rule: Rgba,
    pub list_item: Rgba,
    pub list_enumeration: Rgba,
    pub image: Rgba,
    pub image_text: Rgba,
    pub code_block: Rgba,
}

/// Fully resolved theme for one mode (+ dialog surface).
#[derive(Clone, Debug, Default)]
pub struct Theme {
    pub hues: Vec<(String, [Rgba; 9])>,
    pub categorical: Vec<[Rgba; 9]>,
    pub text: TextTokens,
    pub background: BackgroundTokens,
    pub border: Rgba,
    pub scrollbar: Rgba,
    pub diff: DiffTokens,
    pub syntax: SyntaxTokens,
    pub markdown: MarkdownTokens,
    pub dialog: Option<Box<Theme>>,
    /// `surface("dialog.footer")` (set on the dialog view when the theme overrides `@dialog["@footer"]`).
    pub footer: Option<Box<Theme>>,
    pub mode: Option<Mode>,
}

impl Theme {
    pub fn hue(&self, name: &str, step: u32) -> Rgba {
        let pos = STEPS.iter().position(|s| *s == step).unwrap_or(1);
        self.hues
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, s)| s[pos])
            .unwrap_or_default()
    }
    pub fn accent(&self, step: u32) -> Rgba {
        self.hue("accent", step)
    }
    pub fn interactive(&self, step: u32) -> Rgba {
        self.hue("interactive", step)
    }
    pub fn categorical(&self, i: usize, step: u32) -> Rgba {
        let pos = STEPS.iter().position(|s| *s == step).unwrap_or(1);
        if self.categorical.is_empty() {
            return self.text.base;
        }
        self.categorical[i % self.categorical.len()][pos]
    }

    fn shift(&self, c: Rgba, amount: i64) -> Rgba {
        let Some((hue, pos)) = c.src else { return c };
        let Some((_, scale)) = self.hues.get(hue as usize) else {
            return c;
        };
        let p = (pos as i64 + amount).clamp(0, 8) as usize;
        scale[p]
    }
    pub fn increase(&self, c: Rgba, n: i64) -> Rgba {
        self.shift(c, n)
    }
    pub fn decrease(&self, c: Rgba, n: i64) -> Rgba {
        self.shift(c, -n)
    }
    pub fn dec(&self, c: Rgba) -> Rgba {
        self.decrease(c, 1)
    }
    pub fn source(&self, c: Rgba) -> Option<(&str, u32)> {
        let (hue, pos) = c.src?;
        Some((self.hues.get(hue as usize)?.0.as_str(), STEPS[pos as usize]))
    }

    /// `surface("dialog")`: absolute — the dialog view returns itself.
    pub fn dialog(&self) -> &Theme {
        match &self.dialog {
            Some(d) => d,
            None => self,
        }
    }

    /// `surface("dialog.footer")`: the dialog surface with the theme's `@dialog["@footer"]` overrides; the
    /// dialog view itself when there are none.
    pub fn dialog_footer(&self) -> &Theme {
        let dialog = self.dialog();
        match &dialog.footer {
            Some(f) => f,
            None => dialog,
        }
    }
}
