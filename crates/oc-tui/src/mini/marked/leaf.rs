//! Leaf block tokenizers: space, code, fences, heading, hr, html, def, table, lheading, paragraph and text.

use super::patterns::{
    ANY_PUNCT, CODE, CODE_REMOVE_INDENT, DEF, FENCES, HEADING, HR, HTML, LHEADING, NEWLINE,
    PARAGRAPH, TABLE, TEXT,
};
use super::scan::{cap, exec, indent_code_compensation, js_trim, rtrim, split_cells};
use super::{Kind, Lexer, Token};

impl Lexer {
    pub(super) fn space(&self, src: &str) -> Option<Token> {
        let c = exec(&NEWLINE, src)?;
        let m = cap(&c, 0)?;
        if m.is_empty() {
            return None;
        }
        Some(Token {
            kind: Kind::Space,
            raw: m.to_string(),
        })
    }

    pub(super) fn code(&self, src: &str) -> Option<Token> {
        let c = exec(&CODE, src)?;
        let raw = cap(&c, 0)?.to_string();
        let text = CODE_REMOVE_INDENT.replace_all(&raw, "").to_string();
        Some(Token {
            kind: Kind::Code {
                lang: None,
                text: rtrim(&text, '\n').to_string(),
            },
            raw,
        })
    }

    pub(super) fn fences(&self, src: &str) -> Option<Token> {
        let c = exec(&FENCES, src)?;
        let raw = cap(&c, 0)?.to_string();
        let text = indent_code_compensation(&raw, cap(&c, 3).unwrap_or(""));
        let lang = cap(&c, 2).map(|l| ANY_PUNCT.replace_all(js_trim(l), "$1").to_string());
        Some(Token {
            kind: Kind::Code { lang, text },
            raw,
        })
    }

    pub(super) fn heading(&self, src: &str) -> Option<Token> {
        let c = exec(&HEADING, src)?;
        let raw = cap(&c, 0)?.to_string();
        let mut text = js_trim(cap(&c, 2).unwrap_or("")).to_string();
        if text.ends_with('#') {
            let trimmed = rtrim(&text, '#');
            if trimmed.is_empty() || trimmed.ends_with(' ') {
                text = js_trim(trimmed).to_string();
            }
        }
        Some(Token {
            kind: Kind::Heading {
                depth: cap(&c, 1)?.len(),
                text,
            },
            raw,
        })
    }

    pub(super) fn hr(&self, src: &str) -> Option<Token> {
        let c = exec(&HR, src)?;
        Some(Token {
            kind: Kind::Hr,
            raw: rtrim(cap(&c, 0)?, '\n').to_string(),
        })
    }

    pub(super) fn html(&self, src: &str) -> Option<Token> {
        let c = exec(&HTML, src)?;
        let raw = cap(&c, 0)?.to_string();
        Some(Token {
            kind: Kind::Html { text: raw.clone() },
            raw,
        })
    }

    pub(super) fn def(&self, src: &str) -> Option<Token> {
        let c = exec(&DEF, src)?;
        Some(Token {
            kind: Kind::Def,
            raw: cap(&c, 0)?.to_string(),
        })
    }

    pub(super) fn table(&self, src: &str) -> Option<Token> {
        let c = exec(&TABLE, src)?;
        let c2 = cap(&c, 2)?;
        if !c2.contains([':', '|']) {
            return None;
        }
        let headers = split_cells(cap(&c, 1)?, None);
        let aligns_src = regex::Regex::new(r"^\||\| *$")
            .expect("constant regex pattern is valid")
            .replace_all(c2, "")
            .to_string();
        let aligns: Vec<&str> = aligns_src.split('|').collect();
        let rows: Vec<String> = match cap(&c, 3) {
            Some(r) if !js_trim(r).is_empty() => regex::Regex::new(r"\n[ \t]*$")
                .expect("constant regex pattern is valid")
                .replace(r, "")
                .split('\n')
                .map(|s| s.to_string())
                .collect(),
            _ => vec![],
        };
        if headers.len() != aligns.len() {
            return None;
        }
        let align = aligns
            .iter()
            .map(|a| {
                if regex::Regex::new(r"^ *-+: *$")
                    .expect("constant regex pattern is valid")
                    .is_match(a)
                {
                    Some("right")
                } else if regex::Regex::new(r"^ *:-+: *$")
                    .expect("constant regex pattern is valid")
                    .is_match(a)
                {
                    Some("center")
                } else if regex::Regex::new(r"^ *:-+ *$")
                    .expect("constant regex pattern is valid")
                    .is_match(a)
                {
                    Some("left")
                } else {
                    None
                }
            })
            .collect();
        let n = headers.len();
        let rows = rows.iter().map(|r| split_cells(r, Some(n))).collect();
        Some(Token {
            kind: Kind::Table {
                header: headers,
                align,
                rows,
            },
            raw: cap(&c, 0)?.to_string(),
        })
    }

    pub(super) fn lheading(&self, src: &str) -> Option<Token> {
        let c = exec(&LHEADING, src)?;
        let depth = if cap(&c, 2)?.starts_with('=') { 1 } else { 2 };
        Some(Token {
            kind: Kind::Heading {
                depth,
                text: cap(&c, 1)?.to_string(),
            },
            raw: cap(&c, 0)?.to_string(),
        })
    }

    pub(super) fn paragraph(&self, src: &str) -> Option<Token> {
        let c = exec(&PARAGRAPH, src)?;
        let c1 = cap(&c, 1)?;
        let text = c1.strip_suffix('\n').unwrap_or(c1).to_string();
        Some(Token {
            kind: Kind::Paragraph { text },
            raw: cap(&c, 0)?.to_string(),
        })
    }

    pub(super) fn text(&self, src: &str) -> Option<Token> {
        let c = exec(&TEXT, src)?;
        let raw = cap(&c, 0)?.to_string();
        Some(Token {
            kind: Kind::Text { text: raw.clone() },
            raw,
        })
    }
}
