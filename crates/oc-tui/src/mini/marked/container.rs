//! Container block tokenizers: block quotes and lists.

use super::patterns::{
    ANY_LINE, BLANK, BLOCKQUOTE, BLOCKQUOTE_START, BQ_SETEXT, BQ_SETEXT2, DOUBLE_BLANK, HR, LIST,
    LIST_IS_TASK, LIST_REPLACE_TASK, LIST_TASK_CHECKBOX, re,
};
use super::scan::{cap, exec, js_trim, non_space, rtrim};
use super::{Kind, Lexer, ListItem, Token};
use fancy_regex::Regex;

impl Lexer {
    pub(super) fn blockquote(&mut self, src: &str) -> Option<Token> {
        let c = exec(&BLOCKQUOTE, src)?;
        let whole = rtrim(cap(&c, 0)?, '\n').to_string();
        let mut lines: Vec<String> = whole.split('\n').map(|s| s.to_string()).collect();
        let mut raw = String::new();
        let mut text = String::new();
        let mut tokens: Vec<Token> = Vec::new();
        while !lines.is_empty() {
            let mut in_quote = false;
            let mut current: Vec<String> = Vec::new();
            let mut i = 0;
            while i < lines.len() {
                if BLOCKQUOTE_START.is_match(&lines[i]) {
                    current.push(lines[i].clone());
                    in_quote = true;
                } else if !in_quote {
                    current.push(lines[i].clone());
                } else {
                    break;
                }
                i += 1;
            }
            lines = lines[i..].to_vec();
            let current_raw = current.join("\n");
            let step = BQ_SETEXT.replace_all(&current_raw, "\n    $1").to_string();
            let current_text = BQ_SETEXT2.replace_all(&step, "").to_string();
            raw = if raw.is_empty() {
                current_raw.clone()
            } else {
                format!("{raw}\n{current_raw}")
            };
            text = if text.is_empty() {
                current_text.clone()
            } else {
                format!("{text}\n{current_text}")
            };
            let top = self.top;
            self.top = true;
            self.block_tokens(&current_text, &mut tokens, true);
            self.top = top;
            if lines.is_empty() {
                break;
            }
            match tokens.last().map(|t| t.kind.clone()) {
                Some(Kind::Code { .. }) => break,
                Some(Kind::Blockquote { .. }) => {
                    let old = tokens
                        .last()
                        .expect("last token matched Some above")
                        .clone();
                    let new_text = format!("{}\n{}", old.raw, lines.join("\n"));
                    let new_token = self.blockquote(&new_text)?;
                    raw = format!("{}{}", &raw[..raw.len() - old.raw.len()], new_token.raw);
                    let old_text = old.text().unwrap_or_default().len();
                    text = format!(
                        "{}{}",
                        &text[..text.len().saturating_sub(old_text)],
                        new_token.text().unwrap_or_default()
                    );
                    *tokens.last_mut().expect("last token matched Some above") = new_token;
                    break;
                }
                Some(Kind::List { .. }) => {
                    let old = tokens
                        .last()
                        .expect("last token matched Some above")
                        .clone();
                    let new_text = format!("{}\n{}", old.raw, lines.join("\n"));
                    let new_token = self.list(&new_text)?;
                    raw = format!("{}{}", &raw[..raw.len() - old.raw.len()], new_token.raw);
                    text = format!(
                        "{}{}",
                        &text[..text.len().saturating_sub(old.raw.len())],
                        new_token.raw
                    );
                    lines = new_text[new_token.raw.len()..]
                        .split('\n')
                        .map(|s| s.to_string())
                        .collect();
                    *tokens.last_mut().expect("last token matched Some above") = new_token;
                    continue;
                }
                _ => {}
            }
        }
        Some(Token {
            kind: Kind::Blockquote { text, tokens },
            raw,
        })
    }

    pub(super) fn list(&mut self, src: &str) -> Option<Token> {
        let c = exec(&LIST, src)?;
        let bull = js_trim(cap(&c, 1)?).to_string();
        let ordered = bull.len() > 1;
        let start = if ordered {
            bull[..bull.len() - 1].parse::<u64>().ok()
        } else {
            None
        };
        let bull_re = if ordered {
            format!(r"\d{{1,9}}\{}", &bull[bull.len() - 1..])
        } else {
            format!(r"\{bull}")
        };
        let item_re = re(&format!(r"^( {{0,3}}{bull_re})((?:[\t ][^\n]*)?(?:\n|$))"));
        let mut list_raw = String::new();
        let mut items: Vec<ListItem> = Vec::new();
        let mut loose = false;
        let mut ends_with_blank = false;
        let mut src = src.to_string();
        while !src.is_empty() {
            let mut end_early = false;
            let Some(c) = exec(&item_re, &src) else { break };
            if HR.is_match(&src).unwrap_or(false) {
                break;
            }
            let mut raw = cap(&c, 0).unwrap_or("").to_string();
            let c1 = cap(&c, 1).unwrap_or("").to_string();
            let c2 = cap(&c, 2).unwrap_or("").to_string();
            src = src[raw.len()..].to_string();
            let first_line = c2.split('\n').next().unwrap_or("");
            let lead_tabs = first_line.len() - first_line.trim_start_matches('\t').len();
            let mut line = format!("{}{}", " ".repeat(3 * lead_tabs), &first_line[lead_tabs..]);
            let mut next_line = src.split('\n').next().unwrap_or("").to_string();
            let mut blank_line = js_trim(&line).is_empty();
            let mut indent: i64;
            let mut contents: String;
            if blank_line {
                indent = c1.len() as i64 + 1;
                contents = String::new();
            } else {
                indent = non_space(&c2);
                if indent > 4 {
                    indent = 1;
                }
                contents = line.get(indent.max(0) as usize..).unwrap_or("").to_string();
                indent += c1.len() as i64;
            }
            if blank_line && BLANK.is_match(&next_line) {
                raw.push_str(&next_line);
                raw.push('\n');
                src = src.get(next_line.len() + 1..).unwrap_or("").to_string();
                end_early = true;
            }
            if !end_early {
                let n = indent.clamp(1, 4) - 1;
                let n = n.min(3);
                let next_bullet = re(&format!(
                    r"^ {{0,{n}}}(?:[*+-]|\d{{1,9}}[.)])((?:[ \t][^\n]*)?(?:\n|$))"
                ));
                let hr_re = re(&format!(
                    r"^ {{0,{n}}}((?:- *){{3,}}|(?:_ *){{3,}}|(?:\* *){{3,}})(?:\n+|$)"
                ));
                let fences_begin = re(&format!(r"^ {{0,{n}}}(?:```|~~~)"));
                let heading_begin = re(&format!(r"^ {{0,{n}}}#"));
                let html_begin = re(&format!(r"(?i)^ {{0,{n}}}<(?:[a-z].*>|!--)"));
                while !src.is_empty() {
                    let raw_line = src.split('\n').next().unwrap_or("").to_string();
                    next_line = raw_line.clone();
                    let without_tabs = next_line.replace('\t', "    ");
                    let m = |r: &Regex, s: &str| r.is_match(s).unwrap_or(false);
                    if m(&fences_begin, &next_line)
                        || m(&heading_begin, &next_line)
                        || m(&html_begin, &next_line)
                        || m(&next_bullet, &next_line)
                        || m(&hr_re, &next_line)
                    {
                        break;
                    }
                    if non_space(&without_tabs) >= indent || js_trim(&next_line).is_empty() {
                        contents.push('\n');
                        contents.push_str(without_tabs.get(indent.max(0) as usize..).unwrap_or(""));
                    } else {
                        if blank_line {
                            break;
                        }
                        if non_space(&line.replace('\t', "    ")) >= 4 {
                            break;
                        }
                        if m(&fences_begin, &line) || m(&heading_begin, &line) || m(&hr_re, &line) {
                            break;
                        }
                        contents.push('\n');
                        contents.push_str(&next_line);
                    }
                    if !blank_line && js_trim(&next_line).is_empty() {
                        blank_line = true;
                    }
                    raw.push_str(&raw_line);
                    raw.push('\n');
                    src = src.get(raw_line.len() + 1..).unwrap_or("").to_string();
                    line = without_tabs
                        .get(indent.max(0) as usize..)
                        .unwrap_or("")
                        .to_string();
                }
            }
            if !loose {
                if ends_with_blank {
                    loose = true;
                } else if DOUBLE_BLANK.is_match(&raw) {
                    ends_with_blank = true;
                }
            }
            let task = LIST_IS_TASK.is_match(&contents);
            list_raw.push_str(&raw);
            items.push(ListItem {
                raw,
                task,
                checked: None,
                loose: false,
                text: contents,
                tokens: vec![],
            });
        }
        let last = items.last_mut()?;
        last.raw = last.raw.trim_end().to_string();
        last.text = last.text.trim_end().to_string();
        let list_raw = list_raw.trim_end().to_string();
        for item in items.iter_mut() {
            self.top = false;
            let mut toks = Vec::new();
            self.block_tokens(&item.text.clone(), &mut toks, false);
            item.tokens = toks;
            if item.task {
                item.text = LIST_REPLACE_TASK.replace(&item.text, "").to_string();
                if let Some(first) = item.tokens.first_mut()
                    && matches!(first.kind, Kind::Text { .. } | Kind::Paragraph { .. })
                {
                    first.raw = LIST_REPLACE_TASK.replace(&first.raw, "").to_string();
                    if let Kind::Text { text } | Kind::Paragraph { text } = &mut first.kind {
                        *text = LIST_REPLACE_TASK.replace(text, "").to_string();
                    }
                }
                if let Some(m) = LIST_TASK_CHECKBOX.find(&item.raw) {
                    let checked = m.as_str() != "[ ]";
                    item.checked = Some(checked);
                    let cb = Token {
                        kind: Kind::Checkbox { checked },
                        raw: format!("{} ", m.as_str()),
                    };
                    if loose {
                        match item.tokens.first_mut() {
                            Some(first)
                                if matches!(
                                    first.kind,
                                    Kind::Text { .. } | Kind::Paragraph { .. }
                                ) =>
                            {
                                first.raw = format!("{}{}", cb.raw, first.raw);
                                if let Kind::Text { text } | Kind::Paragraph { text } =
                                    &mut first.kind
                                {
                                    *text = format!("{}{}", cb.raw, text);
                                }
                            }
                            _ => item.tokens.insert(
                                0,
                                Token {
                                    kind: Kind::Paragraph {
                                        text: cb.raw.clone(),
                                    },
                                    raw: cb.raw.clone(),
                                },
                            ),
                        }
                    } else {
                        item.tokens.insert(0, cb);
                    }
                }
            }
            if !loose {
                let spacers: Vec<&Token> = item
                    .tokens
                    .iter()
                    .filter(|t| t.kind == Kind::Space)
                    .collect();
                loose = !spacers.is_empty() && spacers.iter().any(|t| ANY_LINE.is_match(&t.raw));
            }
        }
        if loose {
            for item in items.iter_mut() {
                item.loose = true;
                for t in item.tokens.iter_mut() {
                    if let Kind::Text { text } = &t.kind {
                        t.kind = Kind::Paragraph { text: text.clone() };
                    }
                }
            }
        }
        Some(Token {
            kind: Kind::List {
                ordered,
                start,
                loose,
                items,
            },
            raw: list_raw,
        })
    }
}
