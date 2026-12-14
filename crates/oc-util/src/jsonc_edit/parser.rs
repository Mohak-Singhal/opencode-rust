//! Tolerant JSONC parsing and value construction.

use serde_json::{Map, Value};

use super::scanner::{ScanError, Scanner, SyntaxKind, create_scanner};

/// `ParseErrorCode` with the same numeric values as upstream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ParseErrorCode {
    InvalidSymbol = 1,
    InvalidNumberFormat = 2,
    PropertyNameExpected = 3,
    ValueExpected = 4,
    ColonExpected = 5,
    CommaExpected = 6,
    CloseBraceExpected = 7,
    CloseBracketExpected = 8,
    EndOfFileExpected = 9,
    InvalidCommentToken = 10,
    UnexpectedEndOfComment = 11,
    UnexpectedEndOfString = 12,
    UnexpectedEndOfNumber = 13,
    InvalidUnicode = 14,
    InvalidEscapeCharacter = 15,
    InvalidCharacter = 16,
}

impl ParseErrorCode {
    /// `printParseErrorCode`.
    pub fn name(self) -> &'static str {
        match self {
            Self::InvalidSymbol => "InvalidSymbol",
            Self::InvalidNumberFormat => "InvalidNumberFormat",
            Self::PropertyNameExpected => "PropertyNameExpected",
            Self::ValueExpected => "ValueExpected",
            Self::ColonExpected => "ColonExpected",
            Self::CommaExpected => "CommaExpected",
            Self::CloseBraceExpected => "CloseBraceExpected",
            Self::CloseBracketExpected => "CloseBracketExpected",
            Self::EndOfFileExpected => "EndOfFileExpected",
            Self::InvalidCommentToken => "InvalidCommentToken",
            Self::UnexpectedEndOfComment => "UnexpectedEndOfComment",
            Self::UnexpectedEndOfString => "UnexpectedEndOfString",
            Self::UnexpectedEndOfNumber => "UnexpectedEndOfNumber",
            Self::InvalidUnicode => "InvalidUnicode",
            Self::InvalidEscapeCharacter => "InvalidEscapeCharacter",
            Self::InvalidCharacter => "InvalidCharacter",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseError {
    pub error: ParseErrorCode,
    pub offset: usize,
    pub length: usize,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ParseOptions {
    pub disallow_comments: bool,
    pub allow_trailing_comma: bool,
    pub allow_empty_content: bool,
}

/// Callbacks of `visit`. Offsets/lengths are those of the current token.
pub(super) trait Visitor {
    fn on_object_begin(&mut self, _offset: usize, _length: usize) {}
    fn on_object_property(&mut self, _name: &str, _offset: usize, _length: usize) {}
    fn on_object_end(&mut self, _offset: usize, _length: usize) {}
    fn on_array_begin(&mut self, _offset: usize, _length: usize) {}
    fn on_array_end(&mut self, _offset: usize, _length: usize) {}
    fn on_literal_value(&mut self, _value: Value, _offset: usize, _length: usize) {}
    fn on_separator(&mut self, _sep: char, _offset: usize, _length: usize) {}
    fn on_error(&mut self, _error: ParseErrorCode, _offset: usize, _length: usize) {}
}

struct Visit<'a, 'v, V: Visitor> {
    scanner: Scanner<'a>,
    visitor: &'v mut V,
    options: ParseOptions,
}

/// JS `Number(text)` for a scanned numeric literal, as a JSON value.
fn number_value(text: &str) -> Option<Value> {
    let f: f64 = text.parse().ok()?;
    if !f.is_finite() {
        return None;
    }
    if f.fract() == 0.0 && f.abs() < 9_007_199_254_740_992.0 {
        if f == 0.0 {
            return Some(Value::from(0));
        }
        return Some(Value::from(f as i64));
    }
    serde_json::Number::from_f64(f).map(Value::Number)
}

impl<'a, 'v, V: Visitor> Visit<'a, 'v, V> {
    fn off(&self) -> usize {
        self.scanner.get_token_offset()
    }
    fn tlen(&self) -> usize {
        self.scanner.get_token_length()
    }

    fn scan_next(&mut self) -> SyntaxKind {
        loop {
            let token = self.scanner.scan();
            match self.scanner.get_token_error() {
                ScanError::InvalidUnicode => {
                    self.handle_error(ParseErrorCode::InvalidUnicode, &[], &[])
                }
                ScanError::InvalidEscapeCharacter => {
                    self.handle_error(ParseErrorCode::InvalidEscapeCharacter, &[], &[])
                }
                ScanError::UnexpectedEndOfNumber => {
                    self.handle_error(ParseErrorCode::UnexpectedEndOfNumber, &[], &[])
                }
                ScanError::UnexpectedEndOfComment => {
                    if !self.options.disallow_comments {
                        self.handle_error(ParseErrorCode::UnexpectedEndOfComment, &[], &[])
                    }
                }
                ScanError::UnexpectedEndOfString => {
                    self.handle_error(ParseErrorCode::UnexpectedEndOfString, &[], &[])
                }
                ScanError::InvalidCharacter => {
                    self.handle_error(ParseErrorCode::InvalidCharacter, &[], &[])
                }
                ScanError::None => {}
            }
            match token {
                SyntaxKind::LineCommentTrivia | SyntaxKind::BlockCommentTrivia => {
                    if self.options.disallow_comments {
                        self.handle_error(ParseErrorCode::InvalidCommentToken, &[], &[]);
                    }
                }
                SyntaxKind::Unknown => self.handle_error(ParseErrorCode::InvalidSymbol, &[], &[]),
                SyntaxKind::Trivia | SyntaxKind::LineBreakTrivia => {}
                _ => return token,
            }
        }
    }

    fn handle_error(
        &mut self,
        error: ParseErrorCode,
        skip_until_after: &[SyntaxKind],
        skip_until: &[SyntaxKind],
    ) {
        let (o, l) = (self.off(), self.tlen());
        self.visitor.on_error(error, o, l);
        if skip_until_after.len() + skip_until.len() > 0 {
            let mut token = self.scanner.get_token();
            while token != SyntaxKind::EOF {
                if skip_until_after.contains(&token) {
                    self.scan_next();
                    break;
                } else if skip_until.contains(&token) {
                    break;
                }
                token = self.scan_next();
            }
        }
    }

    fn parse_string(&mut self, is_value: bool) -> bool {
        let value = self.scanner.get_token_value().to_string();
        let (o, l) = (self.off(), self.tlen());
        if is_value {
            self.visitor.on_literal_value(Value::String(value), o, l);
        } else {
            self.visitor.on_object_property(&value, o, l);
        }
        self.scan_next();
        true
    }

    fn parse_literal(&mut self) -> bool {
        let (o, l) = (self.off(), self.tlen());
        match self.scanner.get_token() {
            SyntaxKind::NumericLiteral => {
                let text = self.scanner.get_token_value().to_string();
                let value = match number_value(&text) {
                    Some(v) => v,
                    None => {
                        self.handle_error(ParseErrorCode::InvalidNumberFormat, &[], &[]);
                        Value::from(0)
                    }
                };
                self.visitor.on_literal_value(value, o, l);
            }
            SyntaxKind::NullKeyword => self.visitor.on_literal_value(Value::Null, o, l),
            SyntaxKind::TrueKeyword => self.visitor.on_literal_value(Value::Bool(true), o, l),
            SyntaxKind::FalseKeyword => self.visitor.on_literal_value(Value::Bool(false), o, l),
            _ => return false,
        }
        self.scan_next();
        true
    }

    fn parse_property(&mut self) -> bool {
        use SyntaxKind::*;
        if self.scanner.get_token() != StringLiteral {
            self.handle_error(
                ParseErrorCode::PropertyNameExpected,
                &[],
                &[CloseBraceToken, CommaToken],
            );
            return false;
        }
        self.parse_string(false);
        if self.scanner.get_token() == ColonToken {
            let (o, l) = (self.off(), self.tlen());
            self.visitor.on_separator(':', o, l);
            self.scan_next();
            if !self.parse_value() {
                self.handle_error(
                    ParseErrorCode::ValueExpected,
                    &[],
                    &[CloseBraceToken, CommaToken],
                );
            }
        } else {
            self.handle_error(
                ParseErrorCode::ColonExpected,
                &[],
                &[CloseBraceToken, CommaToken],
            );
        }
        true
    }

    fn parse_object(&mut self) -> bool {
        use SyntaxKind::*;
        let (o, l) = (self.off(), self.tlen());
        self.visitor.on_object_begin(o, l);
        self.scan_next();
        let mut needs_comma = false;
        while self.scanner.get_token() != CloseBraceToken && self.scanner.get_token() != EOF {
            if self.scanner.get_token() == CommaToken {
                if !needs_comma {
                    self.handle_error(ParseErrorCode::ValueExpected, &[], &[]);
                }
                let (o, l) = (self.off(), self.tlen());
                self.visitor.on_separator(',', o, l);
                self.scan_next();
                if self.scanner.get_token() == CloseBraceToken && self.options.allow_trailing_comma
                {
                    break;
                }
            } else if needs_comma {
                self.handle_error(ParseErrorCode::CommaExpected, &[], &[]);
            }
            if !self.parse_property() {
                self.handle_error(
                    ParseErrorCode::ValueExpected,
                    &[],
                    &[CloseBraceToken, CommaToken],
                );
            }
            needs_comma = true;
        }
        let (o, l) = (self.off(), self.tlen());
        self.visitor.on_object_end(o, l);
        if self.scanner.get_token() != CloseBraceToken {
            self.handle_error(ParseErrorCode::CloseBraceExpected, &[CloseBraceToken], &[]);
        } else {
            self.scan_next();
        }
        true
    }

    fn parse_array(&mut self) -> bool {
        use SyntaxKind::*;
        let (o, l) = (self.off(), self.tlen());
        self.visitor.on_array_begin(o, l);
        self.scan_next();
        let mut needs_comma = false;
        while self.scanner.get_token() != CloseBracketToken && self.scanner.get_token() != EOF {
            if self.scanner.get_token() == CommaToken {
                if !needs_comma {
                    self.handle_error(ParseErrorCode::ValueExpected, &[], &[]);
                }
                let (o, l) = (self.off(), self.tlen());
                self.visitor.on_separator(',', o, l);
                self.scan_next();
                if self.scanner.get_token() == CloseBracketToken
                    && self.options.allow_trailing_comma
                {
                    break;
                }
            } else if needs_comma {
                self.handle_error(ParseErrorCode::CommaExpected, &[], &[]);
            }
            if !self.parse_value() {
                self.handle_error(
                    ParseErrorCode::ValueExpected,
                    &[],
                    &[CloseBracketToken, CommaToken],
                );
            }
            needs_comma = true;
        }
        let (o, l) = (self.off(), self.tlen());
        self.visitor.on_array_end(o, l);
        if self.scanner.get_token() != CloseBracketToken {
            self.handle_error(
                ParseErrorCode::CloseBracketExpected,
                &[CloseBracketToken],
                &[],
            );
        } else {
            self.scan_next();
        }
        true
    }

    fn parse_value(&mut self) -> bool {
        match self.scanner.get_token() {
            SyntaxKind::OpenBracketToken => self.parse_array(),
            SyntaxKind::OpenBraceToken => self.parse_object(),
            SyntaxKind::StringLiteral => self.parse_string(true),
            _ => self.parse_literal(),
        }
    }

    fn run(&mut self) -> bool {
        self.scan_next();
        if self.scanner.get_token() == SyntaxKind::EOF {
            if self.options.allow_empty_content {
                return true;
            }
            self.handle_error(ParseErrorCode::ValueExpected, &[], &[]);
            return false;
        }
        if !self.parse_value() {
            self.handle_error(ParseErrorCode::ValueExpected, &[], &[]);
            return false;
        }
        if self.scanner.get_token() != SyntaxKind::EOF {
            self.handle_error(ParseErrorCode::EndOfFileExpected, &[], &[]);
        }
        true
    }
}

pub(super) fn visit<V: Visitor>(text: &str, visitor: &mut V, options: ParseOptions) -> bool {
    let mut v = Visit {
        scanner: create_scanner(text, false),
        visitor,
        options,
    };
    v.run()
}

struct ValueBuilder {
    // (container, property of this container inside its parent)
    stack: Vec<(Value, Option<String>)>,
    current_property: Option<String>,
    root: Option<Value>,
    errors: Vec<ParseError>,
}

impl ValueBuilder {
    fn on_value(&mut self, value: Value) {
        match self.stack.last_mut() {
            None => {
                if self.root.is_none() {
                    self.root = Some(value);
                }
            }
            Some((Value::Array(items), _)) => items.push(value),
            Some((Value::Object(map), _)) => {
                if let Some(name) = &self.current_property {
                    map.insert(name.clone(), value);
                }
            }
            Some(_) => {}
        }
    }
    fn end(&mut self) {
        if let Some((value, property)) = self.stack.pop() {
            self.current_property = property;
            self.on_value(value);
        }
    }
}

impl Visitor for ValueBuilder {
    fn on_object_begin(&mut self, _: usize, _: usize) {
        let property = self.current_property.take();
        self.stack.push((Value::Object(Map::new()), property));
    }
    fn on_object_property(&mut self, name: &str, _: usize, _: usize) {
        self.current_property = Some(name.to_string());
    }
    fn on_object_end(&mut self, _: usize, _: usize) {
        self.end();
    }
    fn on_array_begin(&mut self, _: usize, _: usize) {
        let property = self.current_property.take();
        self.stack.push((Value::Array(Vec::new()), property));
    }
    fn on_array_end(&mut self, _: usize, _: usize) {
        self.end();
    }
    fn on_literal_value(&mut self, value: Value, _: usize, _: usize) {
        self.on_value(value);
    }
    fn on_error(&mut self, error: ParseErrorCode, offset: usize, length: usize) {
        self.errors.push(ParseError {
            error,
            offset,
            length,
        });
    }
}

/// `parse(text, errors, options)`: tolerant parse; always check the errors.
/// Returns `None` where upstream returns `undefined`.
pub fn parse(text: &str, options: ParseOptions) -> (Option<Value>, Vec<ParseError>) {
    let mut builder = ValueBuilder {
        stack: Vec::new(),
        current_property: None,
        root: None,
        errors: Vec::new(),
    };
    visit(text, &mut builder, options);
    while !builder.stack.is_empty() {
        builder.end();
    }
    (builder.root, builder.errors)
}
