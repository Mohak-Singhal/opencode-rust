//! Tokenization of JSONC input.

/// `SyntaxKind` with the same numeric values as upstream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SyntaxKind {
    OpenBraceToken = 1,
    CloseBraceToken = 2,
    OpenBracketToken = 3,
    CloseBracketToken = 4,
    CommaToken = 5,
    ColonToken = 6,
    NullKeyword = 7,
    TrueKeyword = 8,
    FalseKeyword = 9,
    StringLiteral = 10,
    NumericLiteral = 11,
    LineCommentTrivia = 12,
    BlockCommentTrivia = 13,
    LineBreakTrivia = 14,
    Trivia = 15,
    Unknown = 16,
    EOF = 17,
}

/// `ScanError` with the same numeric values as upstream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ScanError {
    None = 0,
    UnexpectedEndOfComment = 1,
    UnexpectedEndOfString = 2,
    UnexpectedEndOfNumber = 3,
    InvalidUnicode = 4,
    InvalidEscapeCharacter = 5,
    InvalidCharacter = 6,
}

const EOF_CH: u32 = u32::MAX;

/// JSON scanner (`createScanner`). If `ignore_trivia` is set, whitespace and
/// comments are skipped by [`Scanner::scan`].
pub struct Scanner<'a> {
    text: &'a str,
    bytes: &'a [u8],
    ignore_trivia: bool,
    pos: usize,
    value: String,
    token_offset: usize,
    token: SyntaxKind,
    line_number: usize,
    line_start_offset: usize,
    token_line_start_offset: usize,
    prev_token_line_start_offset: usize,
    scan_error: ScanError,
}

/// Creates a JSON scanner on the given text.
pub fn create_scanner(text: &str, ignore_trivia: bool) -> Scanner<'_> {
    Scanner {
        text,
        bytes: text.as_bytes(),
        ignore_trivia,
        pos: 0,
        value: String::new(),
        token_offset: 0,
        token: SyntaxKind::Unknown,
        line_number: 0,
        line_start_offset: 0,
        token_line_start_offset: 0,
        prev_token_line_start_offset: 0,
        scan_error: ScanError::None,
    }
}

fn is_white_space(ch: u32) -> bool {
    ch == 32 || ch == 9
}
fn is_line_break(ch: u32) -> bool {
    ch == 10 || ch == 13
}
fn is_digit(ch: u32) -> bool {
    (48..=57).contains(&ch)
}

impl<'a> Scanner<'a> {
    fn len(&self) -> usize {
        self.bytes.len()
    }

    fn ch(&self, pos: usize) -> u32 {
        self.bytes.get(pos).map(|b| *b as u32).unwrap_or(EOF_CH)
    }

    fn slice(&self, start: usize, end: usize) -> &'a str {
        let len = self.text.len();
        let start = start.min(len);
        let end = end.min(len).max(start);
        &self.text[start..end]
    }

    pub fn set_position(&mut self, new_position: usize) {
        self.pos = new_position;
        self.value.clear();
        self.token_offset = 0;
        self.token = SyntaxKind::Unknown;
        self.scan_error = ScanError::None;
    }

    pub fn get_position(&self) -> usize {
        self.pos
    }

    pub fn scan(&mut self) -> SyntaxKind {
        if self.ignore_trivia {
            loop {
                let result = self.scan_next();
                if !matches!(
                    result,
                    SyntaxKind::LineCommentTrivia
                        | SyntaxKind::BlockCommentTrivia
                        | SyntaxKind::LineBreakTrivia
                        | SyntaxKind::Trivia
                ) {
                    return result;
                }
            }
        }
        self.scan_next()
    }

    pub fn get_token(&self) -> SyntaxKind {
        self.token
    }
    pub fn get_token_value(&self) -> &str {
        &self.value
    }
    pub fn get_token_offset(&self) -> usize {
        self.token_offset
    }
    pub fn get_token_length(&self) -> usize {
        self.pos - self.token_offset
    }
    pub fn get_token_start_line(&self) -> usize {
        self.line_start_offset
    }
    pub fn get_token_start_character(&self) -> usize {
        self.token_offset
            .saturating_sub(self.prev_token_line_start_offset)
    }
    pub fn get_token_error(&self) -> ScanError {
        self.scan_error
    }

    fn scan_hex_digits(&mut self, count: usize, exact: bool) -> i64 {
        let mut digits = 0;
        let mut value: i64 = 0;
        while digits < count || !exact {
            let ch = self.ch(self.pos);
            if (48..=57).contains(&ch) {
                value = value * 16 + ch as i64 - 48;
            } else if (65..=70).contains(&ch) {
                value = value * 16 + ch as i64 - 65 + 10;
            } else if (97..=102).contains(&ch) {
                value = value * 16 + ch as i64 - 97 + 10;
            } else {
                break;
            }
            self.pos += 1;
            digits += 1;
        }
        if digits < count {
            value = -1;
        }
        value
    }

    fn scan_number(&mut self) -> String {
        let start = self.pos;
        let len = self.len();
        if self.ch(self.pos) == 48 {
            self.pos += 1;
        } else {
            self.pos += 1;
            while self.pos < len && is_digit(self.ch(self.pos)) {
                self.pos += 1;
            }
        }
        if self.pos < len && self.ch(self.pos) == 46 {
            self.pos += 1;
            if self.pos < len && is_digit(self.ch(self.pos)) {
                self.pos += 1;
                while self.pos < len && is_digit(self.ch(self.pos)) {
                    self.pos += 1;
                }
            } else {
                self.scan_error = ScanError::UnexpectedEndOfNumber;
                return self.slice(start, self.pos).to_string();
            }
        }
        let mut end = self.pos;
        if self.pos < len && (self.ch(self.pos) == 69 || self.ch(self.pos) == 101) {
            self.pos += 1;
            // upstream precedence: `pos < len && ch === '+' || ch === '-'`
            if (self.pos < len && self.ch(self.pos) == 43) || self.ch(self.pos) == 45 {
                self.pos += 1;
            }
            if self.pos < len && is_digit(self.ch(self.pos)) {
                self.pos += 1;
                while self.pos < len && is_digit(self.ch(self.pos)) {
                    self.pos += 1;
                }
                end = self.pos;
            } else {
                self.scan_error = ScanError::UnexpectedEndOfNumber;
            }
        }
        self.slice(start, end).to_string()
    }

    fn scan_string(&mut self) -> String {
        // Built as UTF-16 code units so `😀` pairs combine like JS.
        let mut result: Vec<u16> = Vec::new();
        let push = |result: &mut Vec<u16>, s: &str| result.extend(s.encode_utf16());
        let len = self.len();
        let mut start = self.pos;
        loop {
            if self.pos >= len {
                push(&mut result, self.slice(start, self.pos));
                self.scan_error = ScanError::UnexpectedEndOfString;
                break;
            }
            let ch = self.ch(self.pos);
            if ch == 34 {
                push(&mut result, self.slice(start, self.pos));
                self.pos += 1;
                break;
            }
            if ch == 92 {
                push(&mut result, self.slice(start, self.pos));
                self.pos += 1;
                if self.pos >= len {
                    self.scan_error = ScanError::UnexpectedEndOfString;
                    break;
                }
                let ch2 = self.ch(self.pos);
                self.pos += 1;
                match ch2 {
                    34 => result.push(b'"' as u16),
                    92 => result.push(b'\\' as u16),
                    47 => result.push(b'/' as u16),
                    98 => result.push(0x08),
                    102 => result.push(0x0c),
                    110 => result.push(b'\n' as u16),
                    114 => result.push(b'\r' as u16),
                    116 => result.push(b'\t' as u16),
                    117 => {
                        let ch3 = self.scan_hex_digits(4, true);
                        if ch3 >= 0 {
                            result.push(ch3 as u16);
                        } else {
                            self.scan_error = ScanError::InvalidUnicode;
                        }
                    }
                    _ => self.scan_error = ScanError::InvalidEscapeCharacter,
                }
                start = self.pos;
                continue;
            }
            if ch <= 0x1f {
                if is_line_break(ch) {
                    push(&mut result, self.slice(start, self.pos));
                    self.scan_error = ScanError::UnexpectedEndOfString;
                    break;
                } else {
                    self.scan_error = ScanError::InvalidCharacter;
                }
            }
            self.pos += 1;
        }
        String::from_utf16_lossy(&result)
    }

    fn scan_next(&mut self) -> SyntaxKind {
        self.value.clear();
        self.scan_error = ScanError::None;
        self.token_offset = self.pos;
        self.line_start_offset = self.line_number;
        self.prev_token_line_start_offset = self.token_line_start_offset;
        let len = self.len();
        if self.pos >= len {
            self.token_offset = len;
            self.token = SyntaxKind::EOF;
            return self.token;
        }
        let mut code = self.ch(self.pos);
        if is_white_space(code) {
            loop {
                self.pos += 1;
                self.value.push(char::from_u32(code).unwrap_or(' '));
                code = self.ch(self.pos);
                if !is_white_space(code) {
                    break;
                }
            }
            self.token = SyntaxKind::Trivia;
            return self.token;
        }
        if is_line_break(code) {
            self.pos += 1;
            self.value.push(char::from_u32(code).unwrap_or('\n'));
            if code == 13 && self.ch(self.pos) == 10 {
                self.pos += 1;
                self.value.push('\n');
            }
            self.line_number += 1;
            self.token_line_start_offset = self.pos;
            self.token = SyntaxKind::LineBreakTrivia;
            return self.token;
        }
        let token = match code {
            123 => {
                self.pos += 1;
                SyntaxKind::OpenBraceToken
            }
            125 => {
                self.pos += 1;
                SyntaxKind::CloseBraceToken
            }
            91 => {
                self.pos += 1;
                SyntaxKind::OpenBracketToken
            }
            93 => {
                self.pos += 1;
                SyntaxKind::CloseBracketToken
            }
            58 => {
                self.pos += 1;
                SyntaxKind::ColonToken
            }
            44 => {
                self.pos += 1;
                SyntaxKind::CommaToken
            }
            34 => {
                self.pos += 1;
                self.value = self.scan_string();
                SyntaxKind::StringLiteral
            }
            47 => {
                let start = self.pos;
                if self.ch(self.pos + 1) == 47 {
                    self.pos += 2;
                    while self.pos < len {
                        if is_line_break(self.ch(self.pos)) {
                            break;
                        }
                        self.pos += 1;
                    }
                    self.value = self.slice(start, self.pos).to_string();
                    SyntaxKind::LineCommentTrivia
                } else if self.ch(self.pos + 1) == 42 {
                    self.pos += 2;
                    let safe_length = len.saturating_sub(1);
                    let mut closed = false;
                    while self.pos < safe_length {
                        let ch = self.ch(self.pos);
                        if ch == 42 && self.ch(self.pos + 1) == 47 {
                            self.pos += 2;
                            closed = true;
                            break;
                        }
                        self.pos += 1;
                        if is_line_break(ch) {
                            if ch == 13 && self.ch(self.pos) == 10 {
                                self.pos += 1;
                            }
                            self.line_number += 1;
                            self.token_line_start_offset = self.pos;
                        }
                    }
                    if !closed {
                        self.pos += 1;
                        self.scan_error = ScanError::UnexpectedEndOfComment;
                    }
                    self.value = self.slice(start, self.pos).to_string();
                    SyntaxKind::BlockCommentTrivia
                } else {
                    self.value.push('/');
                    self.pos += 1;
                    SyntaxKind::Unknown
                }
            }
            45 | 48..=57 => {
                let mut number = true;
                if code == 45 {
                    self.value.push('-');
                    self.pos += 1;
                    if self.pos == len || !is_digit(self.ch(self.pos)) {
                        number = false;
                    }
                }
                if number {
                    let n = self.scan_number();
                    self.value.push_str(&n);
                    SyntaxKind::NumericLiteral
                } else {
                    SyntaxKind::Unknown
                }
            }
            _ => {
                while self.pos < len && is_unknown_content_character(code) {
                    self.pos += 1;
                    code = self.ch(self.pos);
                }
                if self.token_offset != self.pos {
                    self.value = self.slice(self.token_offset, self.pos).to_string();
                    match self.value.as_str() {
                        "true" => SyntaxKind::TrueKeyword,
                        "false" => SyntaxKind::FalseKeyword,
                        "null" => SyntaxKind::NullKeyword,
                        _ => SyntaxKind::Unknown,
                    }
                } else {
                    // Only reachable for ASCII specials; keep the char intact.
                    let c = self.text[self.pos..].chars().next().unwrap_or('\u{fffd}');
                    self.value.push(c);
                    self.pos += c.len_utf8().max(1);
                    SyntaxKind::Unknown
                }
            }
        };
        self.token = token;
        token
    }
}

fn is_unknown_content_character(code: u32) -> bool {
    if is_white_space(code) || is_line_break(code) {
        return false;
    }
    !matches!(code, 125 | 93 | 123 | 91 | 34 | 58 | 44 | 47)
}

// ---------------------------------------------------------------------------
// Parser
