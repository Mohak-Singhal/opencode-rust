//! Readers for arguments, groups, delimiters, command names, raw and text groups, and whitespace.

use super::Parser;
use super::lookup::{delimiter_lookup, spacing_width};
use crate::merman::math::types::{LatexParseError, MathNode, row_node};

impl Parser {
    pub(super) fn parse_argument(&mut self) -> Result<MathNode, LatexParseError> {
        self.skip_math_whitespace();
        if self.peek() == '{' {
            return self.parse_group();
        }
        if self.done() {
            return Err(self.fail("Expected an argument"));
        }
        self.parse_atom()
    }
    pub(super) fn parse_group(&mut self) -> Result<MathNode, LatexParseError> {
        self.expect("{")?;
        let body = row_node(self.parse_row(None)?);
        self.expect("}")?;
        Ok(body)
    }
    pub(super) fn parse_optional_argument(&mut self) -> Result<Option<MathNode>, LatexParseError> {
        self.skip_math_whitespace();
        if self.peek() != '[' {
            return Ok(None);
        }
        self.position += 1;
        let body = row_node(self.parse_row(Some(&|p: &Parser| p.peek() == ']'))?);
        self.expect("]")?;
        Ok(Some(body))
    }
    pub(super) fn consume_optional_bracket(&mut self) {
        self.skip_math_whitespace();
        if self.peek() != '[' {
            return;
        }
        let mut depth = 0i32;
        while !self.done() {
            let ch = self.chars[self.position];
            self.position += 1;
            if ch == '[' {
                depth += 1;
            }
            if ch == ']' {
                depth -= 1;
                if depth == 0 {
                    return;
                }
            }
        }
    }
    pub(super) fn read_delimiter(&mut self) -> Result<String, LatexParseError> {
        self.skip_math_whitespace();
        if self.done() {
            return Err(self.fail("Expected a delimiter"));
        }
        let start = self.byte_index();
        if self.peek() == '\\' {
            let command = self.read_command()?;
            if let Some(d) =
                delimiter_lookup(&format!("\\{command}")).or_else(|| delimiter_lookup(&command))
            {
                return Ok(d.to_string());
            }
            if self.strict {
                return Err(self.fail_at(&format!("Unsupported delimiter \\{command}"), start));
            }
            return Ok(format!("\\{command}"));
        }
        let token = self.peek().to_string();
        self.position += 1;
        Ok(delimiter_lookup(&token)
            .map(|s| s.to_string())
            .unwrap_or(token))
    }

    pub(super) fn read_command(&mut self) -> Result<String, LatexParseError> {
        self.expect("\\")?;
        if self.done() {
            return Ok("\\".to_string());
        }
        let next = self.peek();
        if !(next.is_ascii_alphabetic() || next == '@') {
            self.position += 1;
            return Ok(next.to_string());
        }
        let start = self.position;
        while !self.done() && (self.peek().is_ascii_alphabetic() || self.peek() == '@') {
            self.position += 1;
        }
        let command = self.slice(start, self.position);
        if self.peek() == ' ' {
            self.position += 1;
        }
        Ok(command)
    }

    pub(super) fn read_raw_group(&mut self) -> Result<String, LatexParseError> {
        self.skip_math_whitespace();
        self.expect("{")?;
        let start = self.position;
        let mut depth = 1i32;
        while !self.done() {
            let ch = self.peek();
            let idx = self.position;
            self.position += 1;
            let escaped = (ch == '{' || ch == '}') && self.is_escaped(idx);
            if ch == '{' && !escaped {
                depth += 1;
            }
            if ch == '}' && !escaped {
                depth -= 1;
                if depth == 0 {
                    return Ok(self.slice(start, idx));
                }
            }
        }
        Err(self.fail_at("Unterminated group", self.byte_pos[start]))
    }

    pub(super) fn apply_limits_modifier(&mut self, body: &mut [MathNode]) -> bool {
        let rest = self.slice(self.position, self.chars.len());
        let Some(m) = fancy_regex::Regex::new(r"^\\(limits|nolimits)(?![A-Za-z@])")
            .expect("constant regex pattern is valid")
            .captures(&rest)
            .ok()
            .flatten()
        else {
            return false;
        };
        let name = m
            .get(1)
            .expect("capture group is mandatory in the pattern")
            .as_str()
            .to_string();
        self.position += m
            .get(0)
            .expect("group 0 is the whole match")
            .as_str()
            .chars()
            .count();
        let set_limits = |node: &mut MathNode| match node {
            MathNode::Operator { limits, .. } => *limits = name == "limits",
            MathNode::Scripts { base, .. } => {
                if let MathNode::Operator { limits, .. } = &mut **base {
                    *limits = name == "limits";
                }
            }
            _ => {}
        };
        if let Some(last) = body.last_mut() {
            let is_op = matches!(last, MathNode::Operator { .. })
                || matches!(last, MathNode::Scripts { base, .. } if matches!(&**base, MathNode::Operator { .. }));
            if is_op {
                set_limits(last);
            }
        }
        true
    }

    fn is_escaped(&self, index: usize) -> bool {
        let mut count = 0usize;
        let mut cur = index;
        while cur > 0 && self.chars[cur - 1] == '\\' {
            count += 1;
            cur -= 1;
        }
        count % 2 == 1
    }

    pub(super) fn read_text_group(&mut self) -> Result<String, LatexParseError> {
        let raw = self.read_raw_group()?;
        let mut out = String::new();
        let chars: Vec<char> = raw.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if chars[i] == '\\' && i + 1 < chars.len() {
                let c = chars[i + 1];
                if c.is_ascii_alphabetic() || c == '@' {
                    let mut j = i + 1;
                    while j < chars.len() && (chars[j].is_ascii_alphabetic() || chars[j] == '@') {
                        j += 1;
                    }
                    let cmd: String = chars[i + 1..j].iter().collect();
                    if cmd == "textbackslash" {
                        out.push('\\');
                    } else if cmd == "!" { /* drop */
                    } else if let Some(w) = spacing_width(&cmd) {
                        out.push_str(&" ".repeat((w.max(1)) as usize));
                    } else {
                        out.push('\\');
                        out.push_str(&cmd);
                    }
                    i = j;
                    continue;
                }
                // single-char command
                if "{}%#$&_ ".contains(c) {
                    out.push(c);
                } else if c == '!' { /* drop */
                } else if let Some(w) = spacing_width(&c.to_string()) {
                    out.push_str(&" ".repeat((w.max(1)) as usize));
                } else {
                    out.push('\\');
                    out.push(c);
                }
                i += 2;
                continue;
            }
            if chars[i] == '~' {
                out.push(' ');
            } else {
                out.push(chars[i]);
            }
            i += 1;
        }
        Ok(out)
    }

    pub(super) fn read_until_end(&mut self, env: &str) -> Result<String, LatexParseError> {
        let marker = format!("\\end{{{env}}}");
        let rest = self.slice(self.position, self.chars.len());
        match rest.find(&marker) {
            Some(byte_off) => {
                let content = rest[..byte_off].to_string();
                self.position += rest[..byte_off].chars().count() + marker.chars().count();
                Ok(content)
            }
            None => Err(self.fail(&format!("Missing {marker}"))),
        }
    }

    pub(super) fn skip_math_whitespace(&mut self) {
        loop {
            if self.done() {
                break;
            }
            let c = self.peek();
            if c.is_whitespace() {
                self.position += 1;
                continue;
            }
            if c == '%' {
                while !self.done() && self.peek() != '\n' {
                    self.position += 1;
                }
                continue;
            }
            break;
        }
    }
    pub(super) fn expect(&mut self, value: &str) -> Result<(), LatexParseError> {
        if !self.starts_with(value) {
            return Err(self.fail(&format!("Expected \"{value}\"")));
        }
        self.position += value.chars().count();
        Ok(())
    }
}
