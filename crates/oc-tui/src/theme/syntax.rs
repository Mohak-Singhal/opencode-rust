//! Syntax highlighting styles generated from a resolved theme.

use super::color::Rgba;
use super::resolve::Theme;
use std::collections::HashMap;

/// One syntax style rule.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TokenStyle {
    pub fg: Option<Rgba>,
    pub bg: Option<Rgba>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
}

/// The paste chip's text (2.3.0): the page color, dark in dark mode and light in light mode. A transparent page
/// (the system theme) falls back to the selected-row text.
pub fn paste_fg(t: &Theme) -> Rgba {
    if t.background.base.a == 255 {
        t.background.base
    } else {
        t.text.action.primary.focused
    }
}

/// `generateSyntax` (`theme/src/tui/syntax.ts`).
pub struct SyntaxStyle {
    rules: HashMap<String, TokenStyle>,
    pub default: TokenStyle,
}

impl SyntaxStyle {
    pub fn from_theme(t: &Theme) -> SyntaxStyle {
        let mut rules: HashMap<String, TokenStyle> = HashMap::new();
        let mut rule = |scopes: &[&str],
                        fg: Rgba,
                        bold: bool,
                        italic: bool,
                        underline: bool,
                        bg: Option<Rgba>| {
            for s in scopes {
                rules.insert(
                    s.to_string(),
                    TokenStyle {
                        fg: Some(fg),
                        bg,
                        bold,
                        italic,
                        underline,
                    },
                );
            }
        };
        let s = &t.syntax;
        let md = &t.markdown;
        let fb = &t.text.feedback;
        rule(&["default"], t.text.base, false, false, false, None);
        rule(&["prompt"], t.accent(200), false, false, false, None);
        rule(&["extmark.file"], fb.warning.base, true, false, false, None);
        rule(
            &["extmark.agent"],
            t.categorical(0, 200),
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
        rule(&["extmark.skill"], skill, true, false, false, None);
        rule(
            &["extmark.paste"],
            paste_fg(t),
            true,
            false,
            false,
            Some(fb.warning.base),
        );
        rule(
            &["comment", "comment.documentation"],
            s.comment,
            false,
            true,
            false,
            None,
        );
        rule(
            &["string", "symbol", "character.special", "character"],
            s.string,
            false,
            false,
            false,
            None,
        );
        rule(
            &["number", "boolean", "constant", "float"],
            s.number,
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
            s.keyword,
            false,
            true,
            false,
            None,
        );
        rule(&["keyword.type"], s.type_, true, true, false, None);
        rule(
            &["keyword.function", "function.method"],
            s.function,
            false,
            false,
            false,
            None,
        );
        rule(&["keyword"], s.keyword, false, true, false, None);
        rule(
            &[
                "keyword.import",
                "string.escape",
                "string.regexp",
                "tag.attribute",
                "keyword.export",
            ],
            s.keyword,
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
            s.operator,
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
            s.variable,
            false,
            false,
            false,
            None,
        );
        rule(
            &["variable.member", "function", "constructor"],
            s.function,
            false,
            false,
            false,
            None,
        );
        rule(
            &["type", "module", "class", "namespace"],
            s.type_,
            false,
            false,
            false,
            None,
        );
        rule(&["type.definition"], s.type_, true, false, false, None);
        rule(
            &["punctuation", "punctuation.bracket"],
            s.punctuation,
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
            fb.error.base,
            false,
            false,
            false,
            None,
        );
        rule(
            &["keyword.directive", "keyword.modifier", "keyword.exception"],
            s.keyword,
            false,
            true,
            false,
            None,
        );
        rule(
            &["punctuation.special", "tag.delimiter"],
            s.operator,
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
            md.heading,
            true,
            false,
            false,
            None,
        );
        rule(&["markup.heading.1"], md.heading, true, false, true, None);
        rule(
            &["markup.bold", "markup.strong"],
            md.strong,
            true,
            false,
            false,
            None,
        );
        rule(&["markup.italic"], md.emphasis, false, true, false, None);
        rule(&["markup.list"], md.list_item, false, false, false, None);
        rule(&["markup.quote"], md.block_quote, false, true, false, None);
        rule(
            &["markup.raw", "markup.raw.block"],
            md.code,
            false,
            false,
            false,
            None,
        );
        rule(
            &["markup.raw.inline"],
            md.code,
            false,
            false,
            false,
            Some(t.background.base),
        );
        rule(
            &[
                "markup.link",
                "markup.link.url",
                "string.special",
                "string.special.url",
            ],
            md.link,
            false,
            false,
            true,
            None,
        );
        rule(
            &["markup.link.label"],
            md.link_text,
            false,
            false,
            true,
            None,
        );
        rule(&["label"], md.link_text, false, false, false, None);
        rule(
            &["spell", "nospell"],
            t.text.base,
            false,
            false,
            false,
            None,
        );
        rule(&["markup.underline"], t.text.base, false, false, true, None);
        rule(&["comment.error"], fb.error.base, true, true, false, None);
        rule(
            &["comment.warning"],
            fb.warning.base,
            true,
            true,
            false,
            None,
        );
        rule(
            &["comment.todo", "comment.note"],
            fb.info.base,
            true,
            true,
            false,
            None,
        );
        rule(
            &["attribute", "annotation"],
            fb.warning.base,
            false,
            false,
            false,
            None,
        );
        rule(&["tag"], fb.error.base, false, false, false, None);
        rule(
            &["markup.strikethrough", "markup.list.unchecked", "debug"],
            t.text.muted,
            false,
            false,
            false,
            None,
        );
        rule(
            &["markup.list.checked"],
            fb.success.base,
            false,
            false,
            false,
            None,
        );
        rule(
            &["diff.plus"],
            t.diff.text_added,
            false,
            false,
            false,
            Some(t.diff.bg_added),
        );
        rule(
            &["diff.minus"],
            t.diff.text_removed,
            false,
            false,
            false,
            Some(t.diff.bg_removed),
        );
        rule(
            &["diff.delta"],
            t.diff.text_context,
            false,
            false,
            false,
            Some(t.diff.bg_context),
        );
        rule(&["error"], fb.error.base, true, false, false, None);
        rule(&["warning"], fb.warning.base, true, false, false, None);
        rule(&["info"], fb.info.base, false, false, false, None);
        let default = rules["default"];
        SyntaxStyle { rules, default }
    }

    /// Thinking blocks: every style with fg forced to `text.muted`.
    pub fn muted(t: &Theme) -> SyntaxStyle {
        let mut s = SyntaxStyle::from_theme(t);
        for r in s.rules.values_mut() {
            r.fg = Some(t.text.muted);
        }
        s.default.fg = Some(t.text.muted);
        s
    }

    /// Look up a scope with dotted-prefix fallback.
    pub fn get(&self, scope: &str) -> TokenStyle {
        let mut s = scope;
        loop {
            if let Some(r) = self.rules.get(s) {
                return *r;
            }
            match s.rfind('.') {
                Some(i) => s = &s[..i],
                None => return self.default,
            }
        }
    }
}
