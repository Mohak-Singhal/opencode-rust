//! Tokenizer states for comments, CDATA, declarations and raw-text special tags.

use super::*;

impl Tokenizer {
    pub(super) fn state_special_start_sequence<S: TokenSink>(&mut self, c: u8, sink: &mut S) {
        let seq = self.current_sequence.bytes();
        let is_end = self.sequence_index == seq.len();
        let is_match = if is_end {
            is_end_of_tag_section(c)
        } else {
            (c | 0x20) == seq[self.sequence_index]
        };
        if !is_match {
            self.is_special = false;
        } else if !is_end {
            self.sequence_index += 1;
            return;
        }
        self.sequence_index = 0;
        self.state = State::InTagName;
        self.state_in_tag_name(c, sink);
    }

    pub(super) fn state_in_special_tag<S: TokenSink>(&mut self, c: u8, sink: &mut S) {
        let seq = self.current_sequence.bytes();
        if self.sequence_index == seq.len() {
            if c == GT || is_whitespace(c) {
                let end_of_text = self.index - seq.len() as isize;
                if self.section_start < end_of_text {
                    let actual_index = self.index;
                    self.index = end_of_text;
                    sink.ontext(self.section_start, end_of_text);
                    self.index = actual_index;
                }
                self.is_special = false;
                self.section_start = end_of_text + 2;
                self.state_in_closing_tag_name(c, sink);
                return;
            }
            self.sequence_index = 0;
        }
        if (c | 0x20) == seq[self.sequence_index] {
            self.sequence_index += 1;
        } else if self.sequence_index == 0 {
            if self.current_sequence == Sequence::TitleEnd {
                if c == AMP {
                    self.state = State::BeforeEntity;
                }
            } else if self.fast_forward_to(LT, sink) {
                self.sequence_index = 1;
            }
        } else {
            self.sequence_index = usize::from(c == LT);
        }
    }

    pub(super) fn state_cdata_sequence<S: TokenSink>(&mut self, c: u8, sink: &mut S) {
        let seq = Sequence::Cdata.bytes();
        if c == seq[self.sequence_index] {
            self.sequence_index += 1;
            if self.sequence_index == seq.len() {
                self.state = State::InCommentLike;
                self.current_sequence = Sequence::CdataEnd;
                self.sequence_index = 0;
                self.section_start = self.index + 1;
            }
        } else {
            self.sequence_index = 0;
            self.state = State::InDeclaration;
            self.state_in_declaration(c, sink);
        }
    }

    pub(super) fn fast_forward_to<S: TokenSink>(&mut self, c: u8, sink: &S) -> bool {
        loop {
            self.index += 1;
            if self.index >= self.end {
                break;
            }
            if self.char_at(sink, self.index) == c {
                return true;
            }
        }
        self.index = self.end - 1;
        false
    }

    pub(super) fn state_in_comment_like<S: TokenSink>(&mut self, c: u8, sink: &mut S) {
        let seq = self.current_sequence.bytes();
        if c == seq[self.sequence_index] {
            self.sequence_index += 1;
            if self.sequence_index == seq.len() {
                if self.current_sequence == Sequence::CdataEnd {
                    sink.oncdata(self.section_start, self.index, 2);
                } else {
                    sink.oncomment(self.section_start, self.index, 2);
                }
                self.sequence_index = 0;
                self.section_start = self.index + 1;
                self.state = State::Text;
            }
        } else if self.sequence_index == 0 {
            if self.fast_forward_to(seq[0], sink) {
                self.sequence_index = 1;
            }
        } else if c != seq[self.sequence_index - 1] {
            self.sequence_index = 0;
        }
    }

    pub(super) fn start_special(&mut self, sequence: Sequence, offset: usize) {
        self.is_special = true;
        self.current_sequence = sequence;
        self.sequence_index = offset;
        self.state = State::SpecialStartSequence;
    }

    pub(super) fn state_before_declaration(&mut self, c: u8) {
        if c == OPENING_SQUARE_BRACKET {
            self.state = State::CdataSequence;
            self.sequence_index = 0;
        } else {
            self.state = if c == DASH {
                State::BeforeComment
            } else {
                State::InDeclaration
            };
        }
    }

    pub(super) fn state_in_declaration<S: TokenSink>(&mut self, c: u8, sink: &mut S) {
        if c == GT || self.fast_forward_to(GT, sink) {
            sink.ondeclaration(self.section_start, self.index);
            self.state = State::Text;
            self.section_start = self.index + 1;
        }
    }

    pub(super) fn state_in_processing_instruction<S: TokenSink>(&mut self, c: u8, sink: &mut S) {
        if c == GT || self.fast_forward_to(GT, sink) {
            sink.onprocessinginstruction(self.section_start, self.index);
            self.state = State::Text;
            self.section_start = self.index + 1;
        }
    }

    pub(super) fn state_before_comment(&mut self, c: u8) {
        if c == DASH {
            self.state = State::InCommentLike;
            self.current_sequence = Sequence::CommentEnd;
            self.sequence_index = 2;
            self.section_start = self.index + 1;
        } else {
            self.state = State::InDeclaration;
        }
    }

    pub(super) fn state_in_special_comment<S: TokenSink>(&mut self, c: u8, sink: &mut S) {
        if c == GT || self.fast_forward_to(GT, sink) {
            sink.oncomment(self.section_start, self.index, 0);
            self.state = State::Text;
            self.section_start = self.index + 1;
        }
    }

    pub(super) fn state_before_special_s<S: TokenSink>(&mut self, c: u8, sink: &mut S) {
        let lower = c | 0x20;
        if lower == Sequence::ScriptEnd.bytes()[3] {
            self.start_special(Sequence::ScriptEnd, 4);
        } else if lower == Sequence::StyleEnd.bytes()[3] {
            self.start_special(Sequence::StyleEnd, 4);
        } else {
            self.state = State::InTagName;
            self.state_in_tag_name(c, sink);
        }
    }
}
