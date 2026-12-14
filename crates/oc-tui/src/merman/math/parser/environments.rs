//! Parsing of environments, matrices, and `\left`…`\right` pairs.

use super::Parser;
use super::lookup::env_name;
use crate::merman::math::types::{LatexParseError, MathNode, MatrixEnvironment, row_node};

impl Parser {
    pub(super) fn byte_to_char(&self, byte: usize) -> usize {
        self.byte_pos
            .iter()
            .position(|b| *b == byte)
            .unwrap_or(self.position)
    }

    pub(super) fn parse_environment(&mut self) -> Result<MathNode, LatexParseError> {
        let raw_env = self.read_raw_group()?;
        let unstarred = raw_env.strip_suffix('*').unwrap_or(&raw_env);
        let Some(env) = MatrixEnvironment::from_name(unstarred) else {
            if self.strict {
                return Err(self.fail(&format!("Unsupported environment {unstarred}")));
            }
            let content = self.read_until_end(&raw_env)?;
            return Ok(MathNode::Text(content));
        };
        let columns = if env == MatrixEnvironment::Array {
            let raw = self
                .read_raw_group()?
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>();
            if !raw.chars().all(|c| matches!(c, 'l' | 'c' | 'r' | '|'))
                || !raw.chars().any(|c| matches!(c, 'l' | 'c' | 'r'))
            {
                return Err(self.fail("Unsupported array columns; expected l, c, r, and |"));
            }
            Some(raw)
        } else {
            None
        };
        self.parse_matrix(env, &format!("\\end{{{raw_env}}}"), columns)
    }

    pub(super) fn parse_matrix(
        &mut self,
        env: MatrixEnvironment,
        end: &str,
        columns: Option<String>,
    ) -> Result<MathNode, LatexParseError> {
        let mut rows: Vec<Vec<MathNode>> = Vec::new();
        let mut cells: Vec<MathNode> = Vec::new();
        loop {
            self.skip_math_whitespace();
            if self.starts_with(end) && cells.is_empty() {
                break;
            }
            if self.done() {
                break;
            }
            let cell_start = self.position;
            let stop_end = end.to_string();
            let cell_body = self.parse_row(Some(&move |p: &Parser| {
                p.peek() == '&' || p.starts_with("\\\\") || p.starts_with(&stop_end)
            }))?;
            cells.push(row_node(cell_body));
            self.skip_math_whitespace();
            if self.peek() == '&' {
                self.position += 1;
                continue;
            }
            if self.starts_with("\\\\") {
                self.position += 2;
                self.consume_optional_bracket();
                rows.push(std::mem::take(&mut cells));
                continue;
            }
            if self.starts_with(end) {
                break;
            }
            if self.position == cell_start {
                let c = if self.done() {
                    "".to_string()
                } else {
                    self.peek().to_string()
                };
                return Err(self.fail(&format!("Unexpected \"{c}\" in {}", env_name(env))));
            }
        }
        if !self.starts_with(end) {
            return Err(self.fail(&format!("Missing {end}")));
        }
        self.expect(end)?;
        if !cells.is_empty() || rows.is_empty() {
            rows.push(cells);
        }
        Ok(MathNode::Matrix {
            rows,
            environment: env,
            columns,
        })
    }

    pub(super) fn parse_left_right(&mut self) -> Result<MathNode, LatexParseError> {
        let left = self.read_delimiter()?;
        let at_right = |p: &Parser| -> bool {
            p.starts_with("\\right") && !matches!(p.peek_at(6), 'A'..='Z' | 'a'..='z' | '@')
        };
        let body = row_node(self.parse_row(Some(&|p: &Parser| at_right(p)))?);
        if !at_right(self) {
            return Err(self.fail("Missing \\right"));
        }
        self.read_command()?;
        let right = self.read_delimiter()?;
        Ok(MathNode::Delimited {
            left,
            body: Box::new(body),
            right,
        })
    }
}
