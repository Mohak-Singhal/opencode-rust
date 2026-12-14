//! Tokenizer for the legacy date format: tokens, keyword table, and range predicates.

pub(super) const NONE: i64 = i64::MAX;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Token {
    End,
    Number {
        value: i64,
        length: usize,
    },
    Symbol(u16),
    WhiteSpace,
    Keyword {
        kind: Keyword,
        value: i64,
        length: usize,
    },
    Unknown,
    Invalid,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Keyword {
    Invalid,
    MonthName,
    TimeZoneName,
    TimeSeparator,
    AmPm,
}

impl Token {
    pub(super) fn is_number(&self) -> bool {
        matches!(self, Token::Number { .. })
    }
    pub(super) fn number(&self) -> i64 {
        match self {
            Token::Number { value, .. } => *value,
            _ => 0,
        }
    }
    pub(super) fn is_fixed_length_number(&self, n: usize) -> bool {
        matches!(self, Token::Number { length, .. } if *length == n)
    }
    pub(super) fn is_symbol(&self, c: char) -> bool {
        *self == Token::Symbol(c as u16)
    }
    pub(super) fn is_ascii_sign(&self) -> bool {
        self.is_symbol('+') || self.is_symbol('-')
    }
    pub(super) fn ascii_sign(&self) -> i64 {
        if self.is_symbol('-') { -1 } else { 1 }
    }
    pub(super) fn is_keyword_type(&self, kind: Keyword) -> bool {
        matches!(self, Token::Keyword { kind: k, .. } if *k == kind)
    }
    pub(super) fn is_keyword_z(&self) -> bool {
        matches!(
            self,
            Token::Keyword {
                kind: Keyword::TimeZoneName,
                length: 1,
                value: 0
            }
        )
    }
}

/// `IsWhiteSpaceOrLineTerminator`.
fn is_white_space(c: u16) -> bool {
    matches!(
        c,
        0x09 | 0x0b | 0x0c | 0x20 | 0xa0 | 0x1680 | 0x2000
            ..=0x200a | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000 | 0xfeff | 0x0a | 0x0d
    )
}

/// Keyword table: three-letter prefix, kind, value. Words longer than the prefix only match months.
const KEYWORDS: [(&[u8; 3], Keyword, i64); 26] = [
    (b"jan", Keyword::MonthName, 1),
    (b"feb", Keyword::MonthName, 2),
    (b"mar", Keyword::MonthName, 3),
    (b"apr", Keyword::MonthName, 4),
    (b"may", Keyword::MonthName, 5),
    (b"jun", Keyword::MonthName, 6),
    (b"jul", Keyword::MonthName, 7),
    (b"aug", Keyword::MonthName, 8),
    (b"sep", Keyword::MonthName, 9),
    (b"oct", Keyword::MonthName, 10),
    (b"nov", Keyword::MonthName, 11),
    (b"dec", Keyword::MonthName, 12),
    (b"am\0", Keyword::AmPm, 0),
    (b"pm\0", Keyword::AmPm, 12),
    (b"ut\0", Keyword::TimeZoneName, 0),
    (b"utc", Keyword::TimeZoneName, 0),
    (b"z\0\0", Keyword::TimeZoneName, 0),
    (b"gmt", Keyword::TimeZoneName, 0),
    (b"cdt", Keyword::TimeZoneName, -5),
    (b"cst", Keyword::TimeZoneName, -6),
    (b"edt", Keyword::TimeZoneName, -4),
    (b"est", Keyword::TimeZoneName, -5),
    (b"mdt", Keyword::TimeZoneName, -6),
    (b"mst", Keyword::TimeZoneName, -7),
    (b"pdt", Keyword::TimeZoneName, -7),
    (b"pst", Keyword::TimeZoneName, -8),
];

fn keyword(prefix: [u16; 3], length: usize) -> (Keyword, i64) {
    for (word, kind, value) in KEYWORDS
        .iter()
        .chain([(b"t\0\0", Keyword::TimeSeparator, 0)].iter())
    {
        if word.iter().zip(prefix).all(|(a, b)| *a as u16 == b)
            && (length <= 3 || *kind == Keyword::MonthName)
        {
            return (*kind, *value);
        }
    }
    (Keyword::Invalid, 0)
}

pub(super) struct Scanner {
    chars: Vec<u16>,
    pos: usize,
    next: Token,
}

impl Scanner {
    pub(super) fn new(text: &str) -> Self {
        let mut scanner = Scanner {
            chars: text.encode_utf16().collect(),
            pos: 0,
            next: Token::End,
        };
        scanner.next = scanner.scan();
        scanner
    }

    fn ch(&self) -> u16 {
        self.chars.get(self.pos).copied().unwrap_or(0)
    }

    fn at_end(&self) -> bool {
        self.pos >= self.chars.len()
    }

    fn scan(&mut self) -> Token {
        let start = self.pos;
        if self.at_end() {
            return Token::End;
        }
        let c = self.ch();
        if (b'0' as u16..=b'9' as u16).contains(&c) {
            // Cap the value at nine significant digits; longer numerals are skipped.
            let (mut value, mut digits) = (0i64, 0);
            while !self.at_end() && (b'0' as u16..=b'9' as u16).contains(&self.ch()) {
                if digits < 9 {
                    value = value * 10 + (self.ch() - b'0' as u16) as i64;
                }
                digits += 1;
                self.pos += 1;
            }
            return Token::Number {
                value,
                length: self.pos - start,
            };
        }
        for symbol in [':', '-', '+', '.', ')'] {
            if c == symbol as u16 {
                self.pos += 1;
                return Token::Symbol(c);
            }
        }
        if c >= b'A' as u16 && !is_white_space(c) {
            let mut prefix = [0u16; 3];
            let mut length = 0;
            while !self.at_end() && self.ch() >= b'A' as u16 && !is_white_space(self.ch()) {
                if length < 3 {
                    let ch = self.ch();
                    prefix[length] = if (b'A' as u16..=b'Z' as u16).contains(&ch) {
                        ch | 0x20
                    } else {
                        ch
                    };
                }
                length += 1;
                self.pos += 1;
            }
            let (kind, value) = keyword(prefix, length);
            return Token::Keyword {
                kind,
                value,
                length,
            };
        }
        if is_white_space(c) {
            self.pos += 1;
            return Token::WhiteSpace;
        }
        if c == b'(' as u16 {
            let mut balance = 0;
            loop {
                match self.ch() {
                    0x29 => balance -= 1,
                    0x28 => balance += 1,
                    _ => {}
                }
                self.pos += 1;
                if !(balance > 0 && !self.at_end()) {
                    break;
                }
            }
            return Token::Unknown;
        }
        self.pos += 1;
        Token::Unknown
    }

    pub(super) fn next(&mut self) -> Token {
        let token = self.next;
        self.next = self.scan();
        token
    }

    pub(super) fn peek(&self) -> Token {
        self.next
    }

    pub(super) fn skip_symbol(&mut self, c: char) -> bool {
        if self.next.is_symbol(c) {
            self.next();
            return true;
        }
        false
    }
}

pub(super) fn between(x: i64, lo: i64, hi: i64) -> bool {
    x >= lo && x <= hi
}
pub(super) fn is_month(x: i64) -> bool {
    between(x, 1, 12)
}
pub(super) fn is_day(x: i64) -> bool {
    between(x, 1, 31)
}
pub(super) fn is_hour(x: i64) -> bool {
    between(x, 0, 23)
}
pub(super) fn is_minute(x: i64) -> bool {
    between(x, 0, 59)
}
pub(super) fn is_second(x: i64) -> bool {
    between(x, 0, 59)
}
pub(super) fn is_hour12(x: i64) -> bool {
    between(x, 0, 12)
}
pub(super) fn is_millisecond(x: i64) -> bool {
    between(x, 0, 999)
}
