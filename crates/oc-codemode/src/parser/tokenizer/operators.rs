//! Punctuator and operator tokens: acorn's `readToken_*` family and `getTokenFromCode`.

use crate::parser::chars::{EOF_CODE, has_line_break, is_identifier_start};
use crate::parser::state::{PErr, Parser, R, TokVal};
use crate::parser::tokentype::TT;

impl Parser {
    // ## Token reading

    fn read_token_dot(&mut self) -> R<()> {
        let next = self.cc(self.pos + 1);
        if (48..=57).contains(&next) {
            return self.read_number(true);
        }
        let next2 = self.cc(self.pos + 2);
        if next == 46 && next2 == 46 {
            self.pos += 3;
            return self.finish_token(TT::Ellipsis, TokVal::None);
        }
        self.pos += 1;
        self.finish_token(TT::Dot, TokVal::None)
    }

    fn read_token_slash(&mut self) -> R<()> {
        let next = self.cc(self.pos + 1);
        if self.expr_allowed {
            self.pos += 1;
            return self.read_regexp();
        }
        if next == 61 {
            return self.finish_op(TT::Assign, 2);
        }
        self.finish_op(TT::Slash, 1)
    }

    fn read_token_mult_modulo_exp(&mut self, code: u32) -> R<()> {
        let mut next = self.cc(self.pos + 1);
        let mut size = 1;
        let mut ty = if code == 42 { TT::Star } else { TT::Modulo };
        if code == 42 && next == 42 {
            size += 1;
            ty = TT::Starstar;
            next = self.cc(self.pos + 2);
        }
        if next == 61 {
            return self.finish_op(TT::Assign, size + 1);
        }
        self.finish_op(ty, size)
    }

    fn read_token_pipe_amp(&mut self, code: u32) -> R<()> {
        let next = self.cc(self.pos + 1);
        if next == code {
            if self.cc(self.pos + 2) == 61 {
                return self.finish_op(TT::Assign, 3);
            }
            return self.finish_op(
                if code == 124 {
                    TT::LogicalOr
                } else {
                    TT::LogicalAnd
                },
                2,
            );
        }
        if next == 61 {
            return self.finish_op(TT::Assign, 2);
        }
        self.finish_op(
            if code == 124 {
                TT::BitwiseOr
            } else {
                TT::BitwiseAnd
            },
            1,
        )
    }

    fn read_token_caret(&mut self) -> R<()> {
        if self.cc(self.pos + 1) == 61 {
            return self.finish_op(TT::Assign, 2);
        }
        self.finish_op(TT::BitwiseXor, 1)
    }

    fn read_token_plus_min(&mut self, code: u32) -> R<()> {
        let next = self.cc(self.pos + 1);
        if next == code {
            if next == 45
                && self.cc(self.pos + 2) == 62
                && (self.last_tok_end == 0
                    || has_line_break(&self.input, self.last_tok_end, self.pos))
            {
                // A `-->` line comment.
                self.skip_line_comment(3);
                self.skip_space()?;
                return self.next_token();
            }
            return self.finish_op(TT::IncDec, 2);
        }
        if next == 61 {
            return self.finish_op(TT::Assign, 2);
        }
        self.finish_op(TT::PlusMin, 1)
    }

    fn read_token_lt_gt(&mut self, code: u32) -> R<()> {
        let next = self.cc(self.pos + 1);
        let mut size = 1;
        if next == code {
            size = if code == 62 && self.cc(self.pos + 2) == 62 {
                3
            } else {
                2
            };
            if self.cc(self.pos + size) == 61 {
                return self.finish_op(TT::Assign, size + 1);
            }
            return self.finish_op(TT::BitShift, size);
        }
        if next == 33 && code == 60 && self.cc(self.pos + 2) == 45 && self.cc(self.pos + 3) == 45 {
            // `<!--`, an XML-style comment that is a line comment.
            self.skip_line_comment(4);
            self.skip_space()?;
            return self.next_token();
        }
        if next == 61 {
            size = 2;
        }
        self.finish_op(TT::Relational, size)
    }

    fn read_token_eq_excl(&mut self, code: u32) -> R<()> {
        let next = self.cc(self.pos + 1);
        if next == 61 {
            let size = if self.cc(self.pos + 2) == 61 { 3 } else { 2 };
            return self.finish_op(TT::Equality, size);
        }
        if code == 61 && next == 62 {
            self.pos += 2;
            return self.finish_token(TT::Arrow, TokVal::None);
        }
        self.finish_op(if code == 61 { TT::Eq } else { TT::Prefix }, 1)
    }

    fn read_token_question(&mut self) -> R<()> {
        let next = self.cc(self.pos + 1);
        if next == 46 {
            let next2 = self.cc(self.pos + 2);
            // `NaN` past the end compares false both ways.
            if next2 != EOF_CODE && !(48..=57).contains(&next2) {
                return self.finish_op(TT::QuestionDot, 2);
            }
        }
        if next == 63 {
            if self.cc(self.pos + 2) == 61 {
                return self.finish_op(TT::Assign, 3);
            }
            return self.finish_op(TT::Coalesce, 2);
        }
        self.finish_op(TT::Question, 1)
    }

    fn read_token_number_sign(&mut self) -> R<()> {
        self.pos += 1;
        let code = self.full_char_code_at_pos();
        if is_identifier_start(code, true) || code == 92 {
            let word = self.read_word1()?;
            return self.finish_token(TT::PrivateId, TokVal::Word(word));
        }
        Err(self.unexpected_character(self.pos, code))
    }

    fn unexpected_character(&self, pos: usize, code: u32) -> PErr {
        // `codePointToString(NaN)` yields U+10000.
        let ch = if code == EOF_CODE {
            '\u{10000}'
        } else {
            char::from_u32(code).unwrap_or('\u{fffd}')
        };
        self.raise(pos, &format!("Unexpected character '{ch}'"))
    }

    pub(super) fn get_token_from_code(&mut self, code: u32) -> R<()> {
        let simple = match code {
            40 => Some(TT::ParenL),
            41 => Some(TT::ParenR),
            59 => Some(TT::Semi),
            44 => Some(TT::Comma),
            91 => Some(TT::BracketL),
            93 => Some(TT::BracketR),
            123 => Some(TT::BraceL),
            125 => Some(TT::BraceR),
            58 => Some(TT::Colon),
            96 => Some(TT::BackQuote),
            _ => None,
        };
        if let Some(ty) = simple {
            self.pos += 1;
            return self.finish_token(ty, TokVal::None);
        }
        match code {
            46 => self.read_token_dot(),
            48 => {
                let next = self.cc(self.pos + 1);
                match next {
                    120 | 88 => self.read_radix_number(16),
                    111 | 79 => self.read_radix_number(8),
                    98 | 66 => self.read_radix_number(2),
                    _ => self.read_number(false),
                }
            }
            49..=57 => self.read_number(false),
            34 | 39 => self.read_string(code),
            47 => self.read_token_slash(),
            37 | 42 => self.read_token_mult_modulo_exp(code),
            124 | 38 => self.read_token_pipe_amp(code),
            94 => self.read_token_caret(),
            43 | 45 => self.read_token_plus_min(code),
            60 | 62 => self.read_token_lt_gt(code),
            61 | 33 => self.read_token_eq_excl(code),
            63 => self.read_token_question(),
            126 => self.finish_op(TT::Prefix, 1),
            35 => self.read_token_number_sign(),
            _ => Err(self.unexpected_character(self.pos, code)),
        }
    }
}
