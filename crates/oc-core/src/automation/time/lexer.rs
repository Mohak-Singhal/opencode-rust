//! The token reader and scanner behind the `Date.parse` port.

// ---------------------------------------------------------------------------------------------------------------
// `new Date(string)` (Bun: V8's date parser over the UTF-8 bytes)
// ---------------------------------------------------------------------------------------------------------------

/// ECMAScript `WhiteSpace` and `LineTerminator` (what `\s` and `String.prototype.trim` match).
pub(super) fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

/// The bytes Bun hands the date parser: whitespace folded to ASCII spaces (only NBSP for Latin-1 strings), UTF-8.
pub(super) fn parser_bytes(input: &str) -> Vec<u8> {
    if input.is_ascii() {
        return input.as_bytes().to_vec();
    }
    let wide = input.chars().any(|c| c as u32 > 0xFF);
    input
        .chars()
        .map(|c| {
            let fold = if wide {
                matches!(
                    c,
                    '\t' | '\u{0B}'
                        | '\u{0C}'
                        | ' '
                        | '\u{A0}'
                        | '\u{FEFF}'
                        | '\u{1680}'
                        | '\u{2000}'
                        ..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}'
                )
            } else {
                c == '\u{A0}'
            };
            if fold { ' ' } else { c }
        })
        .collect::<String>()
        .into_bytes()
}

pub(super) const K_NONE: i32 = i32::MAX;

pub(super) struct Reader<'a> {
    pub(super) buf: &'a [u8],
    pub(super) index: usize,
    pub(super) ch: u32,
}

impl<'a> Reader<'a> {
    pub(super) fn new(buf: &'a [u8]) -> Self {
        let mut reader = Reader {
            buf,
            index: 0,
            ch: 0,
        };
        reader.next();
        reader
    }
    pub(super) fn next(&mut self) {
        self.ch = self.buf.get(self.index).map(|&b| b as u32).unwrap_or(0);
        self.index += 1;
    }
    pub(super) fn digit(&self) -> bool {
        (b'0' as u32..=b'9' as u32).contains(&self.ch)
    }
    pub(super) fn white_space_char(&self) -> bool {
        matches!(self.ch, 0x09 | 0x0B | 0x0C | 0x20 | 0xA0)
    }
    pub(super) fn alpha_or_above(&self) -> bool {
        self.ch >= b'A' as u32
    }
    pub(super) fn read_unsigned_numeral(&mut self) -> i32 {
        let mut n = 0i32;
        let mut i = 0;
        while self.ch == b'0' as u32 {
            self.next();
        }
        while self.digit() {
            if i < 9 {
                n = n * 10 + (self.ch - b'0' as u32) as i32;
            }
            i += 1;
            self.next();
        }
        n
    }
    pub(super) fn read_word(&mut self) -> ([u32; 3], i32) {
        let mut prefix = [0u32; 3];
        let mut len = 0;
        while self.alpha_or_above() && !self.white_space_char() {
            if len < 3 {
                prefix[len as usize] = self.ch | 0x20;
            }
            self.next();
            len += 1;
        }
        (prefix, len)
    }
    pub(super) fn skip(&mut self, c: u8) -> bool {
        if self.ch == c as u32 {
            self.next();
            true
        } else {
            false
        }
    }
    pub(super) fn skip_white_space(&mut self) -> bool {
        if self.white_space_char() || self.ch == 0x0A || self.ch == 0x0D {
            self.next();
            true
        } else {
            false
        }
    }
    pub(super) fn skip_parentheses(&mut self) -> bool {
        if self.ch != b'(' as u32 {
            return false;
        }
        let mut balance = 0;
        loop {
            if self.ch == b')' as u32 {
                balance -= 1;
            } else if self.ch == b'(' as u32 {
                balance += 1;
            }
            self.next();
            if !(balance > 0 && self.ch != 0) {
                break;
            }
        }
        true
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Kw {
    Invalid,
    Month,
    Zone,
    Separator,
    AmPm,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Tok {
    Invalid,
    Unknown,
    WhiteSpace,
    End,
    Number { value: i32, len: i32 },
    Symbol(u8),
    Keyword { kind: Kw, value: i32, len: i32 },
}

impl Tok {
    pub(super) fn fixed(self, n: i32) -> bool {
        matches!(self, Tok::Number { len, .. } if len == n)
    }
    pub(super) fn number(self) -> i32 {
        match self {
            Tok::Number { value, .. } => value,
            _ => 0,
        }
    }
    pub(super) fn sign(self) -> Option<i32> {
        match self {
            Tok::Symbol(b'+') => Some(1),
            Tok::Symbol(b'-') => Some(-1),
            _ => None,
        }
    }
    pub(super) fn keyword_z(self) -> bool {
        matches!(
            self,
            Tok::Keyword {
                kind: Kw::Zone,
                len: 1,
                value: 0
            }
        )
    }
}

pub(super) const KEYWORDS: [([u8; 3], Kw, i32); 27] = [
    (*b"jan", Kw::Month, 1),
    (*b"feb", Kw::Month, 2),
    (*b"mar", Kw::Month, 3),
    (*b"apr", Kw::Month, 4),
    (*b"may", Kw::Month, 5),
    (*b"jun", Kw::Month, 6),
    (*b"jul", Kw::Month, 7),
    (*b"aug", Kw::Month, 8),
    (*b"sep", Kw::Month, 9),
    (*b"oct", Kw::Month, 10),
    (*b"nov", Kw::Month, 11),
    (*b"dec", Kw::Month, 12),
    (*b"am\0", Kw::AmPm, 0),
    (*b"pm\0", Kw::AmPm, 12),
    (*b"ut\0", Kw::Zone, 0),
    (*b"utc", Kw::Zone, 0),
    (*b"z\0\0", Kw::Zone, 0),
    (*b"gmt", Kw::Zone, 0),
    (*b"cdt", Kw::Zone, -5),
    (*b"cst", Kw::Zone, -6),
    (*b"edt", Kw::Zone, -4),
    (*b"est", Kw::Zone, -5),
    (*b"mdt", Kw::Zone, -6),
    (*b"mst", Kw::Zone, -7),
    (*b"pdt", Kw::Zone, -7),
    (*b"pst", Kw::Zone, -8),
    (*b"t\0\0", Kw::Separator, 0),
];

pub(super) fn keyword(prefix: [u32; 3], len: i32) -> (Kw, i32) {
    for (word, kind, value) in KEYWORDS {
        if (0..3).all(|j| prefix[j] == word[j] as u32) && (len <= 3 || kind == Kw::Month) {
            return (kind, value);
        }
    }
    (Kw::Invalid, 0)
}

pub(super) struct Scanner<'a> {
    pub(super) reader: Reader<'a>,
    pub(super) next: Tok,
}

impl<'a> Scanner<'a> {
    pub(super) fn new(buf: &'a [u8]) -> Self {
        let mut reader = Reader::new(buf);
        let next = Self::scan(&mut reader);
        Scanner { reader, next }
    }
    pub(super) fn scan(r: &mut Reader) -> Tok {
        let pre = r.index;
        if r.ch == 0 {
            return Tok::End;
        }
        if r.digit() {
            let value = r.read_unsigned_numeral();
            return Tok::Number {
                value,
                len: (r.index - pre) as i32,
            };
        }
        for symbol in *b":-+.)" {
            if r.skip(symbol) {
                return Tok::Symbol(symbol);
            }
        }
        if r.alpha_or_above() && !r.white_space_char() {
            let (prefix, len) = r.read_word();
            let (kind, value) = keyword(prefix, len);
            return Tok::Keyword { kind, value, len };
        }
        if r.skip_white_space() {
            return Tok::WhiteSpace;
        }
        if r.skip_parentheses() {
            return Tok::Unknown;
        }
        r.next();
        Tok::Unknown
    }
    pub(super) fn next(&mut self) -> Tok {
        let result = self.next;
        self.next = Self::scan(&mut self.reader);
        result
    }
    pub(super) fn peek(&self) -> Tok {
        self.next
    }
    pub(super) fn skip_symbol(&mut self, symbol: u8) -> bool {
        if self.next == Tok::Symbol(symbol) {
            self.next = Self::scan(&mut self.reader);
            true
        } else {
            false
        }
    }
}

pub(super) fn between(x: i32, lo: i32, hi: i32) -> bool {
    (lo..=hi).contains(&x)
}
