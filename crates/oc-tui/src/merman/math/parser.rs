//! Port of upstream `packages/latex/src/parser.ts`.
use super::limits::{
    DEFAULT_MAX_NESTING_DEPTH, DEFAULT_MAX_SOURCE_LENGTH, assert_nesting_depth,
    assert_source_length, resolve_positive_integer,
};
use super::symbols::*;
use super::types::*;
use std::collections::HashMap;

mod commands;
mod environments;
mod lookup;
mod readers;

use lookup::{
    delimiter_lookup, env_name, infer_role, is_big_command, negate_symbol, spacing_width,
    symbol_lookup,
};

fn accent_kind(name: &str) -> Option<AccentKind> {
    Some(match name {
        "hat" => AccentKind::Hat,
        "widehat" => AccentKind::Widehat,
        "bar" => AccentKind::Bar,
        "overline" => AccentKind::Overline,
        "underline" => AccentKind::Underline,
        "vec" => AccentKind::Vec,
        "tilde" | "widetilde" => AccentKind::Tilde,
        "dot" => AccentKind::Dot,
        "ddot" => AccentKind::Ddot,
        _ => return None,
    })
}
fn variant_kind(name: &str) -> Option<MathVariant> {
    Some(match name {
        "mathrm" | "textrm" | "mathnormal" => MathVariant::Normal,
        "mathbf" | "boldsymbol" | "bm" => MathVariant::Bold,
        "mathit" => MathVariant::Italic,
        "mathsf" => MathVariant::Sans,
        "mathtt" => MathVariant::Monospace,
        "mathbb" => MathVariant::DoubleStruck,
        "mathcal" | "mathscr" => MathVariant::Script,
        "mathfrak" => MathVariant::Fraktur,
        _ => return None,
    })
}

pub fn parse_latex(
    source: &str,
    options: &ParseOptions,
) -> Result<MathNode, Box<dyn std::error::Error>> {
    let expanded = expand_latex_macros(source, options)?;
    let max_depth =
        resolve_positive_integer(options.max_depth, DEFAULT_MAX_NESTING_DEPTH, "maxDepth")
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)?;
    let p = Parser::new(&expanded, options.strict, max_depth);
    p.parse()
        .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)
}

pub fn expand_latex_macros(
    source: &str,
    options: &ParseOptions,
) -> Result<String, Box<dyn std::error::Error>> {
    let max_source = resolve_positive_integer(
        options.max_source_length,
        DEFAULT_MAX_SOURCE_LENGTH,
        "maxSourceLength",
    )
    .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)?;
    let max_expanded =
        resolve_positive_integer(options.max_expanded_length, max_source, "maxExpandedLength")
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)?;
    let max_expand = resolve_positive_integer(options.max_expand, 100, "maxExpand")
        .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)?;
    let max_depth =
        resolve_positive_integer(options.max_depth, DEFAULT_MAX_NESTING_DEPTH, "maxDepth")
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)?;
    assert_source_length(source, max_source)
        .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)?;
    assert_nesting_depth(source, max_depth)
        .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)?;
    let expanded = expand_macros(source, options.macros.as_ref(), max_expand, max_expanded)
        .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)?;
    if expanded != source {
        assert_nesting_depth(&expanded, max_depth)
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)?;
    }
    Ok(expanded)
}

fn expand_macros(
    source: &str,
    macros: Option<&HashMap<String, String>>,
    max_expand: usize,
    max_expanded_length: usize,
) -> Result<String, LatexParseError> {
    assert_source_length(source, max_expanded_length)?;
    let Some(macros) = macros else {
        return Ok(source.to_string());
    };
    if macros.is_empty() {
        return Ok(source.to_string());
    }
    let mut result = source.to_string();
    for _pass in 0..max_expand {
        let mut changed = false;
        let mut cursor = 0usize; // byte index in result
        let mut output_len = 0usize;
        let mut output: Vec<String> = Vec::new();
        let mut i = 0usize;
        let bytes: Vec<char> = result.chars().collect();
        // Work on byte indices via char positions.
        let mut positions: Vec<usize> = result.char_indices().map(|(b, _)| b).collect();
        positions.push(result.len());
        while i < bytes.len() {
            if bytes[i] == '\\' {
                // command: \[A-Za-z@]+ or \.
                let start_char = i;
                let mut j = i + 1;
                if j < bytes.len() && (bytes[j].is_ascii_alphabetic() || bytes[j] == '@') {
                    while j < bytes.len() && (bytes[j].is_ascii_alphabetic() || bytes[j] == '@') {
                        j += 1;
                    }
                } else if j < bytes.len() {
                    j += 1;
                }
                let cmd: String = bytes[start_char..j].iter().collect();
                let byte_start = positions[start_char];
                let byte_end = positions[j];
                let replacement = macros.get(&cmd).or_else(|| macros.get(&cmd[1..]));
                if let Some(repl) = replacement {
                    append_within_limit(
                        &mut output,
                        &result[cursor..byte_start],
                        &mut output_len,
                        max_expanded_length,
                    )?;
                    append_within_limit(&mut output, repl, &mut output_len, max_expanded_length)?;
                    cursor = byte_end;
                    changed = true;
                }
                i = j;
                continue;
            }
            i += 1;
        }
        if !changed {
            return Ok(result);
        }
        append_within_limit(
            &mut output,
            &result[cursor..],
            &mut output_len,
            max_expanded_length,
        )?;
        result = output.join("");
    }
    Err(LatexParseError {
        message: format!("Macro expansion exceeded {max_expand} passes"),
        position: 0,
    })
}

fn append_within_limit(
    output: &mut Vec<String>,
    value: &str,
    current: &mut usize,
    maximum: usize,
) -> Result<(), LatexParseError> {
    // JS lengths are UTF-16 code units.
    let len = value.encode_utf16().count();
    if *current + len > maximum {
        return Err(LatexParseError {
            message: format!("Expanded LaTeX source exceeds the {maximum}-character limit"),
            position: maximum,
        });
    }
    *current += len;
    output.push(value.to_string());
    Ok(())
}

struct Parser {
    chars: Vec<char>,
    byte_pos: Vec<usize>, // char index -> byte offset (len = chars+1)
    position: usize,      // char index
    depth: usize,
    strict: bool,
    max_depth: usize,
}
impl Parser {
    fn new(source: &str, strict: bool, max_depth: usize) -> Self {
        let chars: Vec<char> = source.chars().collect();
        let mut byte_pos: Vec<usize> = source.char_indices().map(|(b, _)| b).collect();
        byte_pos.push(source.len());
        Self {
            chars,
            byte_pos,
            position: 0,
            depth: 0,
            strict,
            max_depth,
        }
    }
    fn byte_index(&self) -> usize {
        self.byte_pos[self.position.min(self.chars.len())]
    }
    fn fail(&self, msg: &str) -> LatexParseError {
        LatexParseError {
            message: msg.to_string(),
            position: self.byte_index(),
        }
    }
    fn fail_at(&self, msg: &str, pos: usize) -> LatexParseError {
        LatexParseError {
            message: msg.to_string(),
            position: pos,
        }
    }
    fn peek(&self) -> char {
        self.chars.get(self.position).copied().unwrap_or('\0')
    }
    fn peek_at(&self, off: usize) -> char {
        self.chars.get(self.position + off).copied().unwrap_or('\0')
    }
    fn done(&self) -> bool {
        self.position >= self.chars.len()
    }
    fn slice(&self, a: usize, b: usize) -> String {
        self.chars[a..b].iter().collect()
    }
    fn starts_with_at(&self, pos: usize, pat: &str) -> bool {
        let pcs: Vec<char> = pat.chars().collect();
        self.chars.len() >= pos + pcs.len() && self.chars[pos..pos + pcs.len()] == pcs[..]
    }
    fn starts_with(&self, pat: &str) -> bool {
        self.starts_with_at(self.position, pat)
    }

    fn parse(mut self) -> Result<MathNode, LatexParseError> {
        let body = self.parse_row(None)?;
        self.skip_math_whitespace();
        if !self.done() {
            let c = self.peek();
            return Err(self.fail(&format!("Unexpected \"{c}\"")));
        }
        Ok(row_node(body))
    }

    fn parse_row(
        &mut self,
        stop: Option<&dyn Fn(&Parser) -> bool>,
    ) -> Result<Vec<MathNode>, LatexParseError> {
        let mut body: Vec<MathNode> = Vec::new();
        loop {
            self.skip_math_whitespace();
            if self.done() {
                break;
            }
            if stop.is_some_and(|s| s(self)) {
                break;
            }
            let cur = self.peek();
            if cur == '}' {
                break;
            }
            if cur == '^' || cur == '_' {
                self.position += 1;
                let script = self.parse_argument()?;
                let previous = body.pop().unwrap_or(MathNode::Row(vec![]));
                let mut sup: Option<Box<MathNode>> = None;
                let mut sub: Option<Box<MathNode>> = None;
                let base = match previous {
                    MathNode::Scripts {
                        base,
                        superscript,
                        subscript,
                    } => {
                        sup = superscript;
                        sub = subscript;
                        base
                    }
                    other => Box::new(other),
                };
                if cur == '^' {
                    sup = Some(Box::new(script));
                } else {
                    sub = Some(Box::new(script));
                }
                body.push(MathNode::Scripts {
                    base,
                    superscript: sup,
                    subscript: sub,
                });
                continue;
            }
            if cur == '\\' && self.apply_limits_modifier(&mut body) {
                continue;
            }
            body.push(self.parse_atom()?);
        }
        Ok(body)
    }

    fn parse_atom(&mut self) -> Result<MathNode, LatexParseError> {
        self.depth += 1;
        if self.depth > self.max_depth {
            self.depth -= 1;
            return Err(self.fail(&format!(
                "LaTeX nesting exceeds the {}-level limit",
                self.max_depth
            )));
        }
        let r = self.parse_atom_inner();
        self.depth -= 1;
        r
    }
    fn parse_atom_inner(&mut self) -> Result<MathNode, LatexParseError> {
        let cur = self.peek();
        if cur == '{' {
            return self.parse_group();
        }
        if cur == '\\' {
            return self.parse_command();
        }
        if cur == '~' {
            self.position += 1;
            return Ok(MathNode::Space(1));
        }
        self.position += 1;
        Ok(MathNode::Symbol {
            value: cur.to_string(),
            role: Some(infer_role(cur)),
        })
    }
}
