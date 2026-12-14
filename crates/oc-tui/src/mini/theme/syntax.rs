//! The syntax style table of the mini themes: `StyleDef` and `MiniSyntax` (`generateSyntax`).

use crate::mini::cell::Color;
use crate::theme::Theme;
use std::collections::HashMap;

/// A syntax style definition (`StyleDefinition`): unset properties do not override when merged.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StyleDef {
    pub fg: Option<Color>,
    pub bg: Option<Color>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underline: Option<bool>,
    pub dim: Option<bool>,
}

impl StyleDef {
    pub fn attrs(&self) -> u8 {
        use crate::mini::cell::attr::*;
        let mut a = 0;
        if self.bold == Some(true) {
            a |= BOLD;
        }
        if self.italic == Some(true) {
            a |= ITALIC;
        }
        if self.underline == Some(true) {
            a |= UNDERLINE;
        }
        if self.dim == Some(true) {
            a |= DIM;
        }
        a
    }
}

/// `SyntaxStyle` built by `generateSyntax(theme)`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MiniSyntax {
    pub styles: HashMap<String, StyleDef>,
}

impl MiniSyntax {
    /// `getStyle(group)`: exact lookup.
    pub fn get(&self, group: &str) -> Option<&StyleDef> {
        self.styles.get(group)
    }
    /// Lookup with the one-level base-scope fallback used by highlighting.
    pub fn resolve(&self, group: &str) -> Option<&StyleDef> {
        self.get(group)
            .or_else(|| group.split_once('.').and_then(|(b, _)| self.get(b)))
    }
    pub fn default_style(&self) -> Option<&StyleDef> {
        self.get("default")
    }

    /// `generateSyntax(theme)` with every color passed through `map`.
    pub fn generate(t: &Theme, map: &dyn Fn(Color) -> Color) -> MiniSyntax {
        let mut styles = HashMap::new();
        let c = |x: crate::theme::Rgba| map(Color::from_theme(x));
        let mut rule = |scopes: &[&str],
                        fg: Color,
                        bold: bool,
                        italic: bool,
                        underline: bool,
                        bg: Option<Color>| {
            for s in scopes {
                styles.insert(
                    s.to_string(),
                    StyleDef {
                        fg: Some(fg),
                        bg,
                        bold: bold.then_some(true),
                        italic: italic.then_some(true),
                        underline: underline.then_some(true),
                        dim: None,
                    },
                );
            }
        };
        let s = &t.syntax;
        let md = &t.markdown;
        let fb = &t.text.feedback;
        rule(&["default"], c(t.text.base), false, false, false, None);
        rule(&["prompt"], c(t.accent(200)), false, false, false, None);
        rule(
            &["extmark.file"],
            c(fb.warning.base),
            true,
            false,
            false,
            None,
        );
        rule(
            &["extmark.agent"],
            c(t.categorical(0, 200)),
            true,
            false,
            false,
            None,
        );
        let skill = if t.categorical.len() > 1 {
            t.categorical(1, 200)
        } else {
            t.categorical(0, 200)
        };
        rule(&["extmark.skill"], c(skill), true, false, false, None);
        rule(
            &["extmark.paste"],
            c(crate::theme::paste_fg(t)),
            true,
            false,
            false,
            Some(c(fb.warning.base)),
        );
        rule(
            &["comment", "comment.documentation"],
            c(s.comment),
            false,
            true,
            false,
            None,
        );
        rule(
            &["string", "symbol", "character.special", "character"],
            c(s.string),
            false,
            false,
            false,
            None,
        );
        rule(
            &["number", "boolean", "constant", "float"],
            c(s.number),
            false,
            false,
            false,
            None,
        );
        rule(
            &[
                "keyword.return",
                "keyword.conditional",
                "keyword.repeat",
                "keyword.coroutine",
            ],
            c(s.keyword),
            false,
            true,
            false,
            None,
        );
        rule(&["keyword.type"], c(s.type_), true, true, false, None);
        rule(
            &["keyword.function", "function.method"],
            c(s.function),
            false,
            false,
            false,
            None,
        );
        rule(&["keyword"], c(s.keyword), false, true, false, None);
        rule(
            &[
                "keyword.import",
                "string.escape",
                "string.regexp",
                "tag.attribute",
                "keyword.export",
            ],
            c(s.keyword),
            false,
            false,
            false,
            None,
        );
        rule(
            &[
                "operator",
                "keyword.operator",
                "punctuation.delimiter",
                "keyword.conditional.ternary",
            ],
            c(s.operator),
            false,
            false,
            false,
            None,
        );
        rule(
            &[
                "variable",
                "variable.parameter",
                "function.method.call",
                "function.call",
                "property",
                "parameter",
                "field",
            ],
            c(s.variable),
            false,
            false,
            false,
            None,
        );
        rule(
            &["variable.member", "function", "constructor"],
            c(s.function),
            false,
            false,
            false,
            None,
        );
        rule(
            &["type", "module", "class", "namespace"],
            c(s.type_),
            false,
            false,
            false,
            None,
        );
        rule(&["type.definition"], c(s.type_), true, false, false, None);
        rule(
            &["punctuation", "punctuation.bracket"],
            c(s.punctuation),
            false,
            false,
            false,
            None,
        );
        rule(
            &[
                "variable.builtin",
                "type.builtin",
                "function.builtin",
                "module.builtin",
                "constant.builtin",
                "variable.super",
            ],
            c(fb.error.base),
            false,
            false,
            false,
            None,
        );
        rule(
            &["keyword.directive", "keyword.modifier", "keyword.exception"],
            c(s.keyword),
            false,
            true,
            false,
            None,
        );
        rule(
            &["punctuation.special", "tag.delimiter"],
            c(s.operator),
            false,
            false,
            false,
            None,
        );
        rule(
            &[
                "markup.heading",
                "markup.heading.2",
                "markup.heading.3",
                "markup.heading.4",
                "markup.heading.5",
                "markup.heading.6",
            ],
            c(md.heading),
            true,
            false,
            false,
            None,
        );
        rule(
            &["markup.heading.1"],
            c(md.heading),
            true,
            false,
            true,
            None,
        );
        rule(
            &["markup.bold", "markup.strong"],
            c(md.strong),
            true,
            false,
            false,
            None,
        );
        rule(&["markup.italic"], c(md.emphasis), false, true, false, None);
        rule(&["markup.list"], c(md.list_item), false, false, false, None);
        rule(
            &["markup.quote"],
            c(md.block_quote),
            false,
            true,
            false,
            None,
        );
        rule(
            &["markup.raw", "markup.raw.block"],
            c(md.code),
            false,
            false,
            false,
            None,
        );
        rule(
            &["markup.raw.inline"],
            c(md.code),
            false,
            false,
            false,
            Some(c(t.background.base)),
        );
        rule(
            &[
                "markup.link",
                "markup.link.url",
                "string.special",
                "string.special.url",
            ],
            c(md.link),
            false,
            false,
            true,
            None,
        );
        rule(
            &["markup.link.label"],
            c(md.link_text),
            false,
            false,
            true,
            None,
        );
        rule(&["label"], c(md.link_text), false, false, false, None);
        rule(
            &["spell", "nospell"],
            c(t.text.base),
            false,
            false,
            false,
            None,
        );
        rule(
            &["markup.underline"],
            c(t.text.base),
            false,
            false,
            true,
            None,
        );
        rule(
            &["comment.error"],
            c(fb.error.base),
            true,
            true,
            false,
            None,
        );
        rule(
            &["comment.warning"],
            c(fb.warning.base),
            true,
            true,
            false,
            None,
        );
        rule(
            &["comment.todo", "comment.note"],
            c(fb.info.base),
            true,
            true,
            false,
            None,
        );
        rule(
            &["attribute", "annotation"],
            c(fb.warning.base),
            false,
            false,
            false,
            None,
        );
        rule(&["tag"], c(fb.error.base), false, false, false, None);
        rule(
            &["markup.strikethrough", "markup.list.unchecked", "debug"],
            c(t.text.muted),
            false,
            false,
            false,
            None,
        );
        rule(
            &["markup.list.checked"],
            c(fb.success.base),
            false,
            false,
            false,
            None,
        );
        rule(
            &["diff.plus"],
            c(t.diff.text_added),
            false,
            false,
            false,
            Some(c(t.diff.bg_added)),
        );
        rule(
            &["diff.minus"],
            c(t.diff.text_removed),
            false,
            false,
            false,
            Some(c(t.diff.bg_removed)),
        );
        rule(
            &["diff.delta"],
            c(t.diff.text_context),
            false,
            false,
            false,
            Some(c(t.diff.bg_context)),
        );
        rule(&["error"], c(fb.error.base), true, false, false, None);
        rule(&["warning"], c(fb.warning.base), true, false, false, None);
        rule(&["info"], c(fb.info.base), false, false, false, None);
        MiniSyntax { styles }
    }
}
