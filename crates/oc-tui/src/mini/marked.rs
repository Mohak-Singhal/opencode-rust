//! Block lexer port of marked 17.0.1 (`Lexer.blockTokens` + block tokenizers, GFM): the token boundaries
//! and `raw` text OpenTUI's `MarkdownRenderable` builds its render blocks from, plus
//! `parseMarkdownIncremental` (`renderables/markdown-parser.ts`).

mod container;
mod leaf;
mod patterns;
mod scan;

pub use scan::split_cells;

#[derive(Clone, Debug, PartialEq)]
pub struct ListItem {
    pub raw: String,
    pub task: bool,
    pub checked: Option<bool>,
    pub loose: bool,
    pub text: String,
    pub tokens: Vec<Token>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Space,
    Code {
        lang: Option<String>,
        text: String,
    },
    Heading {
        depth: usize,
        text: String,
    },
    Hr,
    Blockquote {
        text: String,
        tokens: Vec<Token>,
    },
    List {
        ordered: bool,
        start: Option<u64>,
        loose: bool,
        items: Vec<ListItem>,
    },
    Html {
        text: String,
    },
    Def,
    Table {
        header: Vec<String>,
        align: Vec<Option<&'static str>>,
        rows: Vec<Vec<String>>,
    },
    Paragraph {
        text: String,
    },
    Text {
        text: String,
    },
    Checkbox {
        checked: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub kind: Kind,
    pub raw: String,
}

impl Token {
    pub fn type_name(&self) -> &'static str {
        match self.kind {
            Kind::Space => "space",
            Kind::Code { .. } => "code",
            Kind::Heading { .. } => "heading",
            Kind::Hr => "hr",
            Kind::Blockquote { .. } => "blockquote",
            Kind::List { .. } => "list",
            Kind::Html { .. } => "html",
            Kind::Def => "def",
            Kind::Table { .. } => "table",
            Kind::Paragraph { .. } => "paragraph",
            Kind::Text { .. } => "text",
            Kind::Checkbox { .. } => "checkbox",
        }
    }
    pub fn text(&self) -> Option<&str> {
        match &self.kind {
            Kind::Code { text, .. }
            | Kind::Heading { text, .. }
            | Kind::Blockquote { text, .. }
            | Kind::Html { text }
            | Kind::Paragraph { text }
            | Kind::Text { text } => Some(text),
            _ => None,
        }
    }
}

pub struct Lexer {
    top: bool,
}

impl Lexer {
    pub fn lex(src: &str) -> Vec<Token> {
        let src = src.replace("\r\n", "\n").replace('\r', "\n");
        let mut l = Lexer { top: true };
        let mut tokens = Vec::new();
        l.block_tokens(&src, &mut tokens, false);
        tokens
    }

    fn block_tokens(
        &mut self,
        src: &str,
        tokens: &mut Vec<Token>,
        mut last_paragraph_clipped: bool,
    ) {
        let mut src = src.to_string();
        while !src.is_empty() {
            if let Some(t) = self.space(&src) {
                src = src[t.raw.len()..].to_string();
                if t.raw.len() == 1
                    && let Some(last) = tokens.last_mut()
                {
                    last.raw.push('\n');
                } else {
                    tokens.push(t);
                }
                continue;
            }
            if let Some(t) = self.code(&src) {
                src = src[t.raw.len()..].to_string();
                match tokens.last_mut() {
                    Some(last)
                        if matches!(last.kind, Kind::Paragraph { .. } | Kind::Text { .. }) =>
                    {
                        if !last.raw.ends_with('\n') {
                            last.raw.push('\n');
                        }
                        last.raw.push_str(&t.raw);
                        let add = t.text().unwrap_or_default().to_string();
                        if let Kind::Paragraph { text } | Kind::Text { text } = &mut last.kind {
                            text.push('\n');
                            text.push_str(&add);
                        }
                    }
                    _ => tokens.push(t),
                }
                continue;
            }
            if let Some(t) = self
                .fences(&src)
                .or_else(|| self.heading(&src))
                .or_else(|| self.hr(&src))
            {
                src = src[t.raw.len()..].to_string();
                tokens.push(t);
                continue;
            }
            if let Some(t) = self.blockquote(&src) {
                src = src[t.raw.len()..].to_string();
                tokens.push(t);
                continue;
            }
            if let Some(t) = self.list(&src) {
                src = src[t.raw.len()..].to_string();
                tokens.push(t);
                continue;
            }
            if let Some(t) = self.html(&src) {
                src = src[t.raw.len()..].to_string();
                tokens.push(t);
                continue;
            }
            if let Some(t) = self.def(&src) {
                src = src[t.raw.len()..].to_string();
                match tokens.last_mut() {
                    Some(last)
                        if matches!(last.kind, Kind::Paragraph { .. } | Kind::Text { .. }) =>
                    {
                        if !last.raw.ends_with('\n') {
                            last.raw.push('\n');
                        }
                        last.raw.push_str(&t.raw);
                        if let Kind::Paragraph { text } | Kind::Text { text } = &mut last.kind {
                            text.push('\n');
                            text.push_str(&t.raw);
                        }
                    }
                    _ => tokens.push(t),
                }
                continue;
            }
            if let Some(t) = self.table(&src).or_else(|| self.lheading(&src)) {
                src = src[t.raw.len()..].to_string();
                tokens.push(t);
                continue;
            }
            if self.top
                && let Some(t) = self.paragraph(&src)
            {
                let len = t.raw.len();
                match tokens.last_mut() {
                    Some(last)
                        if last_paragraph_clipped
                            && matches!(last.kind, Kind::Paragraph { .. }) =>
                    {
                        if !last.raw.ends_with('\n') {
                            last.raw.push('\n');
                        }
                        last.raw.push_str(&t.raw);
                        let add = t.text().unwrap_or_default().to_string();
                        if let Kind::Paragraph { text } = &mut last.kind {
                            text.push('\n');
                            text.push_str(&add);
                        }
                    }
                    _ => tokens.push(t),
                }
                last_paragraph_clipped = false;
                src = src[len..].to_string();
                continue;
            }
            if let Some(t) = self.text(&src) {
                src = src[t.raw.len()..].to_string();
                match tokens.last_mut() {
                    Some(last) if matches!(last.kind, Kind::Text { .. }) => {
                        if !last.raw.ends_with('\n') {
                            last.raw.push('\n');
                        }
                        last.raw.push_str(&t.raw);
                        let add = t.text().unwrap_or_default().to_string();
                        if let Kind::Text { text } = &mut last.kind {
                            text.push('\n');
                            text.push_str(&add);
                        }
                    }
                    _ => tokens.push(t),
                }
                continue;
            }
            // Infinite-loop guard: consume one character as text.
            let c = src
                .chars()
                .next()
                .expect("src is non-empty in the tokenizer loop");
            tokens.push(Token {
                kind: Kind::Text {
                    text: c.to_string(),
                },
                raw: c.to_string(),
            });
            src = src[c.len_utf8()..].to_string();
        }
        self.top = true;
    }
}

/// `ParseState`: the tokens of the current content and how many leading tokens are stable.
#[derive(Clone, Debug, Default)]
pub struct ParseState {
    pub content: String,
    pub tokens: Vec<Token>,
    pub stable: usize,
}

/// `parseMarkdownIncremental(content, prev, trailingUnstable)`.
pub fn parse_incremental(
    content: &str,
    prev: Option<&ParseState>,
    trailing_unstable: usize,
) -> ParseState {
    let Some(prev) = prev.filter(|p| !p.tokens.is_empty()) else {
        let tokens = Lexer::lex(content);
        let stable = tokens.len().saturating_sub(trailing_unstable);
        return ParseState {
            content: content.to_string(),
            tokens,
            stable,
        };
    };
    let mut offset = 0;
    let mut reuse: usize = 0;
    for t in &prev.tokens {
        if offset + t.raw.len() <= content.len() && content[offset..].starts_with(&t.raw) {
            reuse += 1;
            offset += t.raw.len();
        } else {
            break;
        }
    }
    reuse = reuse.saturating_sub(trailing_unstable);
    let offset: usize = prev.tokens[..reuse].iter().map(|t| t.raw.len()).sum();
    let mut tokens: Vec<Token> = prev.tokens[..reuse].to_vec();
    let remaining = &content[offset..];
    if remaining.is_empty() {
        return ParseState {
            content: content.to_string(),
            stable: tokens.len(),
            tokens,
        };
    }
    let new = Lexer::lex(remaining);
    let stable = if trailing_unstable == 0 {
        tokens.len() + new.len()
    } else {
        tokens.len()
    };
    tokens.extend(new);
    ParseState {
        content: content.to_string(),
        tokens,
        stable,
    }
}

#[cfg(test)]
mod tests;
