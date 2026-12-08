//! Port of upstream `packages/latex/src/parser.ts`.
use super::limits::{
    DEFAULT_MAX_NESTING_DEPTH, DEFAULT_MAX_SOURCE_LENGTH, assert_nesting_depth,
    assert_source_length, resolve_positive_integer,
};
use super::symbols::*;
use super::types::*;
use std::collections::HashMap;

const MATRIX_ENVIRONMENTS: [&str; 13] = [
    "matrix",
    "pmatrix",
    "bmatrix",
    "Bmatrix",
    "vmatrix",
    "Vmatrix",
    "cases",
    "aligned",
    "align",
    "gathered",
    "gather",
    "smallmatrix",
    "array",
];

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
    let mut p = Parser::new(&expanded, options.strict, max_depth);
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

struct Parser<'a> {
    source: &'a str,
    chars: Vec<char>,
    byte_pos: Vec<usize>, // char index -> byte offset (len = chars+1)
    position: usize,      // char index
    depth: usize,
    strict: bool,
    max_depth: usize,
}
impl<'a> Parser<'a> {
    fn new(source: &'a str, strict: bool, max_depth: usize) -> Self {
        let chars: Vec<char> = source.chars().collect();
        let mut byte_pos: Vec<usize> = source.char_indices().map(|(b, _)| b).collect();
        byte_pos.push(source.len());
        Self {
            source,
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

    fn parse_command(&mut self) -> Result<MathNode, LatexParseError> {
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
                        .unwrap()
                        .captures(&rest)
                        .ok()
                        .flatten()
                    {
                        self.position += m.get(0).unwrap().as_str().chars().count();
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

    fn byte_to_char(&self, byte: usize) -> usize {
        self.byte_pos
            .iter()
            .position(|b| *b == byte)
            .unwrap_or(self.position)
    }

    fn parse_environment(&mut self) -> Result<MathNode, LatexParseError> {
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

    fn parse_matrix(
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

    fn parse_left_right(&mut self) -> Result<MathNode, LatexParseError> {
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

    fn parse_argument(&mut self) -> Result<MathNode, LatexParseError> {
        self.skip_math_whitespace();
        if self.peek() == '{' {
            return self.parse_group();
        }
        if self.done() {
            return Err(self.fail("Expected an argument"));
        }
        self.parse_atom()
    }
    fn parse_group(&mut self) -> Result<MathNode, LatexParseError> {
        self.expect("{")?;
        let body = row_node(self.parse_row(None)?);
        self.expect("}")?;
        Ok(body)
    }
    fn parse_optional_argument(&mut self) -> Result<Option<MathNode>, LatexParseError> {
        self.skip_math_whitespace();
        if self.peek() != '[' {
            return Ok(None);
        }
        self.position += 1;
        let body = row_node(self.parse_row(Some(&|p: &Parser| p.peek() == ']'))?);
        self.expect("]")?;
        Ok(Some(body))
    }
    fn consume_optional_bracket(&mut self) {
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
    fn read_delimiter(&mut self) -> Result<String, LatexParseError> {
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

    fn read_command(&mut self) -> Result<String, LatexParseError> {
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

    fn read_raw_group(&mut self) -> Result<String, LatexParseError> {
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

    fn apply_limits_modifier(&mut self, body: &mut Vec<MathNode>) -> bool {
        let rest = self.slice(self.position, self.chars.len());
        let Some(m) = fancy_regex::Regex::new(r"^\\(limits|nolimits)(?![A-Za-z@])")
            .unwrap()
            .captures(&rest)
            .ok()
            .flatten()
        else {
            return false;
        };
        let name = m.get(1).unwrap().as_str().to_string();
        self.position += m.get(0).unwrap().as_str().chars().count();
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

    fn read_text_group(&mut self) -> Result<String, LatexParseError> {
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

    fn read_until_end(&mut self, env: &str) -> Result<String, LatexParseError> {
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

    fn skip_math_whitespace(&mut self) {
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
    fn expect(&mut self, value: &str) -> Result<(), LatexParseError> {
        if !self.starts_with(value) {
            return Err(self.fail(&format!("Expected \"{value}\"")));
        }
        self.position += value.chars().count();
        Ok(())
    }
}

fn env_name(e: MatrixEnvironment) -> &'static str {
    match e {
        MatrixEnvironment::Matrix => "matrix",
        MatrixEnvironment::Pmatrix => "pmatrix",
        MatrixEnvironment::Bmatrix => "bmatrix",
        MatrixEnvironment::BMatrixCap => "Bmatrix",
        MatrixEnvironment::Vmatrix => "vmatrix",
        MatrixEnvironment::VMatrixCap => "Vmatrix",
        MatrixEnvironment::Cases => "cases",
        MatrixEnvironment::Aligned => "aligned",
        MatrixEnvironment::Align => "align",
        MatrixEnvironment::Gathered => "gathered",
        MatrixEnvironment::Gather => "gather",
        MatrixEnvironment::Smallmatrix => "smallmatrix",
        MatrixEnvironment::Array => "array",
    }
}

fn is_big_command(cmd: &str) -> bool {
    // /^(?:big|Big|bigg|Bigg)[lrm]?$/ — longest-prefix match matters ("bigg" vs "big").
    for b in ["bigg", "Bigg", "big", "Big"] {
        if let Some(rest) = cmd.strip_prefix(b) {
            return rest.is_empty() || (rest.len() == 1 && matches!(rest, "l" | "r" | "m"));
        }
    }
    false
}

fn spacing_width(cmd: &str) -> Option<i32> {
    SPACING_COMMANDS
        .iter()
        .find(|(k, _)| *k == cmd)
        .map(|(_, v)| *v)
}
fn symbol_lookup(cmd: &str) -> Option<(&'static str, Option<SymbolRole>)> {
    for (tab, role) in [
        (ORDINARY_TABLE.as_slice(), SymbolRole::Ordinary),
        (BINARY_TABLE.as_slice(), SymbolRole::Binary),
        (RELATION_TABLE.as_slice(), SymbolRole::Relation),
        (ARROWS_TABLE.as_slice(), SymbolRole::Relation),
        (PUNCTUATION_TABLE.as_slice(), SymbolRole::Punctuation),
    ] {
        if let Some((_, v)) = tab.iter().find(|(k, _)| *k == cmd) {
            return Some((v, Some(role)));
        }
    }
    None
}
fn delimiter_lookup(key: &str) -> Option<&'static str> {
    DELIMITERTABLE_TABLE
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| *v)
}

fn infer_role(c: char) -> SymbolRole {
    if "+-*/×÷±∓".contains(c) {
        SymbolRole::Binary
    } else if "=<>≤≥≠≈∈∉⊂⊃".contains(c) {
        SymbolRole::Relation
    } else if ",;:".contains(c) {
        SymbolRole::Punctuation
    } else if "([{".contains(c) {
        SymbolRole::Opening
    } else if ")]}".contains(c) {
        SymbolRole::Closing
    } else {
        SymbolRole::Ordinary
    }
}

fn negate_symbol(value: &str) -> String {
    match value {
        "=" => "≠".into(),
        "∈" => "∉".into(),
        "∋" => "∌".into(),
        "≡" => "≢".into(),
        "≈" => "≉".into(),
        "∼" => "≁".into(),
        "<" => "≮".into(),
        ">" => "≯".into(),
        "≤" => "≰".into(),
        "≥" => "≱".into(),
        "⊂" => "⊄".into(),
        "⊃" => "⊅".into(),
        "⊆" => "⊈".into(),
        "⊇" => "⊉".into(),
        "∣" => "∤".into(),
        "∥" => "∦".into(),
        _ => format!("{value}\u{338}"),
    }
}
