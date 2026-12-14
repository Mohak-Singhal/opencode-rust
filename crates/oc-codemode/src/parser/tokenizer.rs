//! The tokenizer (acorn's `tokenize.js` and the context tracking of `tokencontext.js`).

use super::chars::{
    has_line_break, is_identifier_char, is_identifier_start, is_new_line, is_non_ascii_whitespace,
    next_line_break, push_code_point,
};
use super::state::{Parser, R, TokVal};
use super::tokentype::{Ctx, TT};
use std::rc::Rc;

mod literals;
mod operators;

/// Every operator's source text, so token values need no allocation.
fn op_text(s: &[u16]) -> &'static str {
    const OPS: &[&str] = &[
        "=", "!", "~", "+", "-", "*", "/", "%", "**", "<", ">", "<=", ">=", "==", "!=", "===",
        "!==", "<<", ">>", ">>>", "&", "|", "^", "&&", "||", "??", "++", "--", "+=", "-=", "*=",
        "/=", "%=", "**=", "<<=", ">>=", ">>>=", "&=", "|=", "^=", "&&=", "||=", "??=", "?", "?.",
    ];
    OPS.iter()
        .find(|op| op.len() == s.len() && op.bytes().zip(s).all(|(a, &b)| a as u16 == b))
        .copied()
        .unwrap_or("")
}

impl Parser {
    // ## Token-level API

    /// acorn's `next(ignoreEscapeSequenceInKeyword)`.
    pub(super) fn next(&mut self, ignore_escape_in_keyword: bool) -> R<()> {
        if !ignore_escape_in_keyword
            && self.contains_esc
            && let Some(kw) = self.ty.keyword()
        {
            return Err(self.raise(self.start, &format!("Escape sequence in keyword {kw}")));
        }
        self.last_tok_end = self.end;
        self.last_tok_start = self.start;
        self.last_tok_start_loc = self.start_loc;
        self.next_token()
    }

    pub(super) fn cur_context(&self) -> Option<Ctx> {
        self.context.last().copied()
    }

    pub(super) fn next_token(&mut self) -> R<()> {
        let cur = self.cur_context();
        if !cur.is_some_and(Ctx::preserve_space) {
            self.skip_space()?;
        }
        self.start = self.pos;
        self.start_loc = self.cur_position();
        if self.pos >= self.input.len() {
            return self.finish_token(TT::Eof, TokVal::None);
        }
        if cur == Some(Ctx::QTmpl) {
            return self.try_read_template_token();
        }
        let code = self.full_char_code_at_pos();
        self.read_token(code)
    }

    fn read_token(&mut self, code: u32) -> R<()> {
        if is_identifier_start(code, true) || code == 92 {
            return self.read_word();
        }
        self.get_token_from_code(code)
    }

    pub(super) fn full_char_code_at_pos(&self) -> u32 {
        let code = self.cc(self.pos);
        if code <= 0xd7ff || code >= 0xdc00 {
            return code;
        }
        let next = self.cc(self.pos + 1);
        if next <= 0xdbff || next >= 0xe000 {
            // A lone high surrogate cannot occur in input that came from a Rust string.
            return code;
        }
        (code << 10) + next - 0x35fdc00
    }

    fn skip_block_comment(&mut self) -> R<()> {
        let start = self.pos;
        self.pos += 2;
        let Some(end) = super::chars::find(&self.input, &[b'*' as u16, b'/' as u16], self.pos)
        else {
            return Err(self.raise(self.pos - 2, "Unterminated comment"));
        };
        self.pos = end + 2;
        let mut pos = start;
        while let Some(next_break) = next_line_break(&self.input, pos, self.pos) {
            self.cur_line += 1;
            self.line_start = next_break;
            pos = next_break;
        }
        Ok(())
    }

    pub(super) fn skip_line_comment(&mut self, start_skip: usize) {
        self.pos += start_skip;
        let mut ch = self.cc(self.pos);
        while self.pos < self.input.len() && !is_new_line(ch) {
            self.pos += 1;
            ch = self.cc(self.pos);
        }
    }

    /// Skips whitespace and comments before a token.
    fn skip_space(&mut self) -> R<()> {
        while self.pos < self.input.len() {
            let ch = self.input[self.pos] as u32;
            match ch {
                32 | 160 => self.pos += 1,
                13 | 10 | 8232 | 8233 => {
                    if ch == 13 && self.cc(self.pos + 1) == 10 {
                        self.pos += 1;
                    }
                    self.pos += 1;
                    self.cur_line += 1;
                    self.line_start = self.pos;
                }
                47 => match self.cc(self.pos + 1) {
                    42 => self.skip_block_comment()?,
                    47 => self.skip_line_comment(2),
                    _ => break,
                },
                _ => {
                    if (ch > 8 && ch < 14) || (ch >= 5760 && is_non_ascii_whitespace(ch)) {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    /// Ends the current token: sets its end, type and value, and updates the context.
    pub(super) fn finish_token(&mut self, ty: TT, val: TokVal) -> R<()> {
        self.end = self.pos;
        let prev = self.ty;
        self.ty = ty;
        self.value = val;
        self.update_context(prev);
        Ok(())
    }

    fn finish_op(&mut self, ty: TT, size: usize) -> R<()> {
        let end = (self.pos + size).min(self.input.len());
        let text = op_text(&self.input[self.pos..end]);
        self.pos += size;
        self.finish_token(ty, TokVal::Op(text))
    }

    // ## Context tracking

    fn brace_is_block(&self, prev: TT) -> bool {
        let parent = self.cur_context();
        if parent == Some(Ctx::FExpr) || parent == Some(Ctx::FStat) {
            return true;
        }
        if prev == TT::Colon && (parent == Some(Ctx::BStat) || parent == Some(Ctx::BExpr)) {
            return parent != Some(Ctx::BExpr);
        }
        if prev == TT::Return || (prev == TT::Name && self.expr_allowed) {
            return has_line_break(&self.input, self.last_tok_end, self.start);
        }
        if matches!(prev, TT::Else | TT::Semi | TT::Eof | TT::ParenR | TT::Arrow) {
            return true;
        }
        if prev == TT::BraceL {
            return parent == Some(Ctx::BStat);
        }
        if matches!(prev, TT::Var | TT::Const | TT::Name) {
            return false;
        }
        !self.expr_allowed
    }

    pub(super) fn in_generator_context(&self) -> bool {
        for ctx in self.context.iter().skip(1).rev() {
            if ctx.is_function() {
                return ctx.generator();
            }
        }
        false
    }

    fn update_context(&mut self, prev: TT) {
        let ty = self.ty;
        if ty.is_keyword() && prev == TT::Dot {
            self.expr_allowed = false;
            return;
        }
        match ty {
            TT::ParenR | TT::BraceR => {
                if self.context.len() == 1 {
                    self.expr_allowed = true;
                    return;
                }
                let mut out = self.context.pop();
                if out == Some(Ctx::BStat) && self.cur_context().is_some_and(Ctx::is_function) {
                    out = self.context.pop();
                }
                self.expr_allowed = !out.is_some_and(Ctx::is_expr);
            }
            TT::BraceL => {
                let ctx = if self.brace_is_block(prev) {
                    Ctx::BStat
                } else {
                    Ctx::BExpr
                };
                self.context.push(ctx);
                self.expr_allowed = true;
            }
            TT::DollarBraceL => {
                self.context.push(Ctx::BTmpl);
                self.expr_allowed = true;
            }
            TT::ParenL => {
                let statement_parens = matches!(prev, TT::If | TT::For | TT::With | TT::While);
                self.context.push(if statement_parens {
                    Ctx::PStat
                } else {
                    Ctx::PExpr
                });
                self.expr_allowed = true;
            }
            TT::IncDec => {}
            TT::Function | TT::Class => {
                let cur = self.cur_context();
                if prev.before_expr()
                    && prev != TT::Else
                    && !(prev == TT::Semi && cur != Some(Ctx::PStat))
                    && !(prev == TT::Return
                        && has_line_break(&self.input, self.last_tok_end, self.start))
                    && !((prev == TT::Colon || prev == TT::BraceL) && cur == Some(Ctx::BStat))
                {
                    self.context.push(Ctx::FExpr);
                } else {
                    self.context.push(Ctx::FStat);
                }
                self.expr_allowed = false;
            }
            TT::Colon => {
                if self.cur_context().is_some_and(Ctx::is_function) {
                    self.context.pop();
                }
                self.expr_allowed = true;
            }
            TT::BackQuote => {
                if self.cur_context() == Some(Ctx::QTmpl) {
                    self.context.pop();
                } else {
                    self.context.push(Ctx::QTmpl);
                }
                self.expr_allowed = false;
            }
            TT::Star => {
                if prev == TT::Function
                    && let Some(last) = self.context.last_mut()
                {
                    *last = if *last == Ctx::FExpr {
                        Ctx::FExprGen
                    } else {
                        Ctx::FGen
                    };
                }
                self.expr_allowed = true;
            }
            TT::Name => {
                let mut allowed = false;
                if prev != TT::Dot {
                    let word = self.word_value();
                    if (word == Some("of") && !self.expr_allowed)
                        || (word == Some("yield") && self.in_generator_context())
                    {
                        allowed = true;
                    }
                }
                self.expr_allowed = allowed;
            }
            _ => self.expr_allowed = ty.before_expr(),
        }
    }

    /// acorn's `overrideContext`.
    pub(super) fn override_context(&mut self, ctx: Ctx) {
        if let Some(last) = self.context.last_mut() {
            *last = ctx;
        }
    }

    /// Reads an identifier (handling `\u` escapes) and sets `contains_esc`.
    pub(super) fn read_word1(&mut self) -> R<Rc<str>> {
        self.contains_esc = false;
        let mut word: Vec<u16> = Vec::new();
        let mut first = true;
        let mut chunk_start = self.pos;
        while self.pos < self.input.len() {
            let ch = self.full_char_code_at_pos();
            if is_identifier_char(ch, true) {
                self.pos += if ch <= 0xffff { 1 } else { 2 };
            } else if ch == 92 {
                self.contains_esc = true;
                word.extend_from_slice(&self.input[chunk_start..self.pos]);
                let esc_start = self.pos;
                self.pos += 1;
                if self.cc(self.pos) != 117 {
                    return Err(self.invalid_string_token(
                        self.pos,
                        "Expecting Unicode escape sequence \\uXXXX",
                    ));
                }
                self.pos += 1;
                let esc = self.read_code_point()? as u32;
                let ok = if first {
                    is_identifier_start(esc, true)
                } else {
                    is_identifier_char(esc, true)
                };
                if !ok {
                    return Err(self.invalid_string_token(esc_start, "Invalid Unicode escape"));
                }
                push_code_point(&mut word, esc);
                chunk_start = self.pos;
            } else {
                break;
            }
            first = false;
        }
        word.extend_from_slice(&self.input[chunk_start..self.pos]);
        Ok(Rc::from(String::from_utf16_lossy(&word)))
    }

    fn read_word(&mut self) -> R<()> {
        let word = self.read_word1()?;
        let ty = TT::from_keyword(&word).unwrap_or(TT::Name);
        self.finish_token(ty, TokVal::Word(word))
    }
}
