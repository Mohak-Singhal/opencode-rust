//! Parsing of `\command` atoms.

use super::lookup::{
    delimiter_lookup, is_big_command, negate_symbol, spacing_width, symbol_lookup,
};
use super::{Parser, accent_kind, variant_kind};
use crate::merman::math::symbols::{LARGEOPERATORS_TABLE, NAMED_OPERATORS};
use crate::merman::math::types::{
    LatexParseError, MathNode, MatrixEnvironment, NumeratorAlign, row_node,
};

impl Parser {
    pub(super) fn parse_command(&mut self) -> Result<MathNode, LatexParseError> {
        let start = self.byte_index();
        let command = self.read_command()?;
        match command.as_str() {
            "\\" => return Ok(MathNode::Row(vec![])),
            "begin" => return self.parse_environment(),
            "frac" | "dfrac" | "tfrac" | "cfrac" => {
                self.skip_math_whitespace();
                let mut align: Option<NumeratorAlign> = None;
                if command == "cfrac" && self.peek() == '[' {
                    // /^\[([lr]?)\]/
                    let rest = self.slice(self.position, self.chars.len());
                    if let Some(m) = fancy_regex::Regex::new(r"^\[([lr]?)\]")
                        .expect("constant regex pattern is valid")
                        .captures(&rest)
                        .ok()
                        .flatten()
                    {
                        self.position += m
                            .get(0)
                            .expect("group 0 is the whole match")
                            .as_str()
                            .chars()
                            .count();
                        let g = m.get(1).map(|x| x.as_str()).unwrap_or("");
                        if g == "l" {
                            align = Some(NumeratorAlign::Left);
                        } else if g == "r" {
                            align = Some(NumeratorAlign::Right);
                        }
                    } else {
                        return Err(
                            self.fail("Unsupported \\cfrac alignment; expected [l], [r], or []")
                        );
                    }
                }
                let num = self.parse_argument()?;
                let den = self.parse_argument()?;
                return Ok(MathNode::Fraction {
                    numerator: Box::new(num),
                    denominator: Box::new(den),
                    bar: true,
                    numerator_align: align,
                });
            }
            "binom" | "dbinom" | "tbinom" => {
                let num = self.parse_argument()?;
                let den = self.parse_argument()?;
                let frac = MathNode::Fraction {
                    numerator: Box::new(num),
                    denominator: Box::new(den),
                    bar: false,
                    numerator_align: None,
                };
                return Ok(MathNode::Delimited {
                    left: "(".into(),
                    body: Box::new(frac),
                    right: ")".into(),
                });
            }
            "sqrt" => {
                let index = self.parse_optional_argument()?;
                let body = self.parse_argument()?;
                return Ok(MathNode::Root {
                    body: Box::new(body),
                    index: index.map(Box::new),
                });
            }
            "left" => return self.parse_left_right(),
            "middle" => {
                let d = self.read_delimiter()?;
                return Ok(MathNode::Symbol {
                    value: d,
                    role: None,
                });
            }
            "right" => {
                self.position = self.byte_to_char(start);
                return Err(self.fail_at("Unexpected \\right", start));
            }
            "textcolor" => {
                let color = self.read_raw_group()?;
                let body = self.parse_argument()?;
                return Ok(MathNode::Color {
                    color,
                    body: Box::new(body),
                });
            }
            "color" => {
                let color = self.read_raw_group()?;
                let body = row_node(self.parse_row(None)?);
                return Ok(MathNode::Color {
                    color,
                    body: Box::new(body),
                });
            }
            "not" => {
                let target = self.parse_atom()?;
                if let MathNode::Symbol { value, role } = target {
                    return Ok(MathNode::Symbol {
                        value: negate_symbol(&value),
                        role,
                    });
                }
                return Ok(MathNode::Row(vec![
                    MathNode::Symbol {
                        value: "¬".into(),
                        role: None,
                    },
                    target,
                ]));
            }
            "pmod" => {
                let arg = self.parse_argument()?;
                return Ok(MathNode::Row(vec![
                    MathNode::Space(1),
                    MathNode::Text("(mod ".into()),
                    arg,
                    MathNode::Text(")".into()),
                ]));
            }
            "mod" | "bmod" => {
                return Ok(MathNode::Operator {
                    value: "mod".into(),
                    limits: false,
                });
            }
            "displaylines" => {
                self.skip_math_whitespace();
                self.expect("{")?;
                return self.parse_matrix(MatrixEnvironment::Gathered, "}", None);
            }
            "limits" | "nolimits" | "displaystyle" | "textstyle" | "scriptstyle"
            | "scriptscriptstyle" => {
                return Ok(MathNode::Row(vec![]));
            }
            "backslash" => {
                return Ok(MathNode::Symbol {
                    value: "\\".into(),
                    role: None,
                });
            }
            "{" | "}" | "%" | "#" | "$" | "&" | "_" => {
                return Ok(MathNode::Symbol {
                    value: command.clone(),
                    role: None,
                });
            }
            _ => {}
        }
        if let Some(accent) = accent_kind(&command) {
            let body = self.parse_argument()?;
            return Ok(MathNode::Accent {
                accent,
                body: Box::new(body),
            });
        }
        if let Some(variant) = variant_kind(&command) {
            let body = if command == "textrm" {
                MathNode::Text(self.read_text_group()?)
            } else {
                self.parse_argument()?
            };
            return Ok(MathNode::Variant {
                variant,
                body: Box::new(body),
            });
        }
        if command == "text" || command == "mbox" {
            return Ok(MathNode::Text(self.read_text_group()?));
        }
        if command == "operatorname" {
            let limits = self.peek() == '*';
            if limits {
                self.position += 1;
            }
            return Ok(MathNode::Operator {
                value: self.read_text_group()?,
                limits,
            });
        }
        if command == "overset" || command == "stackrel" {
            let over = self.parse_argument()?;
            let base = self.parse_argument()?;
            return Ok(MathNode::OverUnder {
                base: Box::new(base),
                over: Some(Box::new(over)),
                under: None,
            });
        }
        if command == "underset" {
            let under = self.parse_argument()?;
            let base = self.parse_argument()?;
            return Ok(MathNode::OverUnder {
                base: Box::new(base),
                over: None,
                under: Some(Box::new(under)),
            });
        }
        if command == "overbrace" || command == "underbrace" {
            let body = self.parse_argument()?;
            return Ok(MathNode::Brace {
                body: Box::new(body),
                over: command == "overbrace",
            });
        }
        if is_big_command(&command) {
            let d = self.read_delimiter()?;
            return Ok(MathNode::Symbol {
                value: d,
                role: None,
            });
        }
        if let Some(w) = spacing_width(&command) {
            return Ok(MathNode::Space(w));
        }
        if let Some((value, role)) = symbol_lookup(&command) {
            return Ok(MathNode::Symbol {
                value: value.to_string(),
                role,
            });
        }
        if let Some(op) = LARGEOPERATORS_TABLE.iter().find(|(k, _)| *k == command) {
            let limits = !command.contains("int");
            return Ok(MathNode::Operator {
                value: op.1.to_string(),
                limits,
            });
        }
        if NAMED_OPERATORS.contains(&command.as_str()) {
            let limits = command.starts_with("lim") || command == "min" || command == "max";
            return Ok(MathNode::Operator {
                value: command.clone(),
                limits,
            });
        }
        if let Some(d) =
            delimiter_lookup(&format!("\\{command}")).or_else(|| delimiter_lookup(&command))
        {
            return Ok(MathNode::Symbol {
                value: d.to_string(),
                role: None,
            });
        }
        if self.strict {
            return Err(self.fail_at(&format!("Unsupported command \\{command}"), start));
        }
        Ok(MathNode::Text(format!("\\{command}")))
    }
}
