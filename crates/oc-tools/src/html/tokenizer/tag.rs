//! Tokenizer states for tag names and attributes.

use super::*;

impl Tokenizer {
    pub(super) fn state_before_tag_name<S: TokenSink>(&mut self, c: u8, sink: &mut S) {
        if c == EXCLAMATION_MARK {
            self.state = State::BeforeDeclaration;
            self.section_start = self.index + 1;
        } else if c == QUESTIONMARK {
            self.state = State::InProcessingInstruction;
            self.section_start = self.index + 1;
        } else if is_ascii_alpha(c) {
            let lower = c | 0x20;
            self.section_start = self.index;
            if lower == Sequence::TitleEnd.bytes()[2] {
                self.start_special(Sequence::TitleEnd, 3);
            } else {
                self.state = if lower == Sequence::ScriptEnd.bytes()[2] {
                    State::BeforeSpecialS
                } else {
                    State::InTagName
                };
            }
        } else if c == SLASH {
            self.state = State::BeforeClosingTagName;
        } else {
            self.state = State::Text;
            self.state_text(c, sink);
        }
    }

    pub(super) fn state_in_tag_name<S: TokenSink>(&mut self, c: u8, sink: &mut S) {
        if is_end_of_tag_section(c) {
            sink.onopentagname(self.section_start, self.index);
            self.section_start = -1;
            self.state = State::BeforeAttributeName;
            self.state_before_attribute_name(c, sink);
        }
    }

    pub(super) fn state_before_closing_tag_name(&mut self, c: u8) {
        if is_whitespace(c) {
            // Ignore
        } else if c == GT {
            self.state = State::Text;
        } else {
            self.state = if is_ascii_alpha(c) {
                State::InClosingTagName
            } else {
                State::InSpecialComment
            };
            self.section_start = self.index;
        }
    }

    pub(super) fn state_in_closing_tag_name<S: TokenSink>(&mut self, c: u8, sink: &mut S) {
        if c == GT || is_whitespace(c) {
            sink.onclosetag(self.section_start, self.index);
            self.section_start = -1;
            self.state = State::AfterClosingTagName;
            self.state_after_closing_tag_name(c, sink);
        }
    }

    pub(super) fn state_after_closing_tag_name<S: TokenSink>(&mut self, c: u8, sink: &mut S) {
        if c == GT || self.fast_forward_to(GT, sink) {
            self.state = State::Text;
            self.base_state = State::Text;
            self.section_start = self.index + 1;
        }
    }

    pub(super) fn state_before_attribute_name<S: TokenSink>(&mut self, c: u8, sink: &mut S) {
        if c == GT {
            sink.onopentagend(self.index);
            if self.is_special {
                self.state = State::InSpecialTag;
                self.sequence_index = 0;
            } else {
                self.state = State::Text;
            }
            self.base_state = self.state;
            self.section_start = self.index + 1;
        } else if c == SLASH {
            self.state = State::InSelfClosingTag;
        } else if !is_whitespace(c) {
            self.state = State::InAttributeName;
            self.section_start = self.index;
        }
    }

    pub(super) fn state_in_self_closing_tag<S: TokenSink>(&mut self, c: u8, sink: &mut S) {
        if c == GT {
            sink.onselfclosingtag(self.index);
            self.state = State::Text;
            self.base_state = State::Text;
            self.section_start = self.index + 1;
            self.is_special = false;
        } else if !is_whitespace(c) {
            self.state = State::BeforeAttributeName;
            self.state_before_attribute_name(c, sink);
        }
    }

    pub(super) fn state_in_attribute_name<S: TokenSink>(&mut self, c: u8, sink: &mut S) {
        if c == EQ || is_end_of_tag_section(c) {
            sink.onattribname(self.section_start, self.index);
            self.section_start = -1;
            self.state = State::AfterAttributeName;
            self.state_after_attribute_name(c, sink);
        }
    }

    pub(super) fn state_after_attribute_name<S: TokenSink>(&mut self, c: u8, sink: &mut S) {
        if c == EQ {
            self.state = State::BeforeAttributeValue;
        } else if c == SLASH || c == GT {
            sink.onattribend(QuoteType::NoValue, self.index);
            self.state = State::BeforeAttributeName;
            self.state_before_attribute_name(c, sink);
        } else if !is_whitespace(c) {
            sink.onattribend(QuoteType::NoValue, self.index);
            self.state = State::InAttributeName;
            self.section_start = self.index;
        }
    }

    pub(super) fn state_before_attribute_value<S: TokenSink>(&mut self, c: u8, sink: &mut S) {
        if c == DOUBLE_QUOTE {
            self.state = State::InAttributeValueDq;
            self.section_start = self.index + 1;
        } else if c == SINGLE_QUOTE {
            self.state = State::InAttributeValueSq;
            self.section_start = self.index + 1;
        } else if !is_whitespace(c) {
            self.section_start = self.index;
            self.state = State::InAttributeValueNq;
            self.state_in_attribute_value_no_quotes(c, sink);
        }
    }

    pub(super) fn handle_in_attribute_value<S: TokenSink>(
        &mut self,
        c: u8,
        quote: u8,
        sink: &mut S,
    ) {
        if c == quote {
            sink.onattribdata(self.section_start, self.index);
            self.section_start = -1;
            sink.onattribend(
                if quote == DOUBLE_QUOTE {
                    QuoteType::Double
                } else {
                    QuoteType::Single
                },
                self.index,
            );
            self.state = State::BeforeAttributeName;
        } else if c == AMP {
            self.base_state = self.state;
            self.state = State::BeforeEntity;
        }
    }

    pub(super) fn state_in_attribute_value_no_quotes<S: TokenSink>(&mut self, c: u8, sink: &mut S) {
        if is_whitespace(c) || c == GT {
            sink.onattribdata(self.section_start, self.index);
            self.section_start = -1;
            sink.onattribend(QuoteType::Unquoted, self.index);
            self.state = State::BeforeAttributeName;
            self.state_before_attribute_name(c, sink);
        } else if c == AMP {
            self.base_state = self.state;
            self.state = State::BeforeEntity;
        }
    }
}
