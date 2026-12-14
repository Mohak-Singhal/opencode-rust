//! Line-by-line port of htmlparser2 8.0.2 `lib/esm/Tokenizer.js` for the
//! default HTML mode (`xmlMode: false`, `decodeEntities: true`).
//!
//! The original walks UTF-16 code units. Every character the state machine
//! inspects is ASCII and no ASCII comparison can match a UTF-8 lead or
//! continuation byte, so walking UTF-8 bytes produces the same events at the
//! same character boundaries. The whole document is kept in one slice;
//! `write(end)` makes the bytes up to `end` available, which matches
//! htmlparser2's chunked `write` calls.

use super::entities::{
    HTML_DECODE_TREE, VALUE_LENGTH, determine_branch, replace_code_point, tree_at,
};

const TAB: u8 = 9;
const NEW_LINE: u8 = 10;
const FORM_FEED: u8 = 12;
const CARRIAGE_RETURN: u8 = 13;
const SPACE: u8 = 32;
const EXCLAMATION_MARK: u8 = 33;
const NUMBER: u8 = 35;
const AMP: u8 = 38;
const SINGLE_QUOTE: u8 = 39;
const DOUBLE_QUOTE: u8 = 34;
const DASH: u8 = 45;
const SLASH: u8 = 47;
const ZERO: u8 = 48;
const NINE: u8 = 57;
const SEMI: u8 = 59;
const LT: u8 = 60;
const EQ: u8 = 61;
const GT: u8 = 62;
const QUESTIONMARK: u8 = 63;
const UPPER_A: u8 = 65;
const LOWER_A: u8 = 97;
const UPPER_F: u8 = 70;
const LOWER_F: u8 = 102;
const UPPER_Z: u8 = 90;
const LOWER_Z: u8 = 122;
const LOWER_X: u8 = 120;
const OPENING_SQUARE_BRACKET: u8 = 91;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Text,
    BeforeTagName,
    InTagName,
    InSelfClosingTag,
    BeforeClosingTagName,
    InClosingTagName,
    AfterClosingTagName,
    BeforeAttributeName,
    InAttributeName,
    AfterAttributeName,
    BeforeAttributeValue,
    InAttributeValueDq,
    InAttributeValueSq,
    InAttributeValueNq,
    BeforeDeclaration,
    InDeclaration,
    InProcessingInstruction,
    BeforeComment,
    CdataSequence,
    InSpecialComment,
    InCommentLike,
    BeforeSpecialS,
    SpecialStartSequence,
    InSpecialTag,
    BeforeEntity,
    BeforeNumericEntity,
    InNamedEntity,
    InNumericEntity,
    InHexEntity,
}

fn is_whitespace(c: u8) -> bool {
    c == SPACE || c == NEW_LINE || c == TAB || c == FORM_FEED || c == CARRIAGE_RETURN
}
fn is_end_of_tag_section(c: u8) -> bool {
    c == SLASH || c == GT || is_whitespace(c)
}
fn is_number(c: u8) -> bool {
    (ZERO..=NINE).contains(&c)
}
fn is_ascii_alpha(c: u8) -> bool {
    (LOWER_A..=LOWER_Z).contains(&c) || (UPPER_A..=UPPER_Z).contains(&c)
}
fn is_hex_digit(c: u8) -> bool {
    (UPPER_A..=UPPER_F).contains(&c) || (LOWER_A..=LOWER_F).contains(&c)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum QuoteType {
    NoValue,
    Unquoted,
    Single,
    Double,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Sequence {
    Cdata,
    CdataEnd,
    CommentEnd,
    ScriptEnd,
    StyleEnd,
    TitleEnd,
}

impl Sequence {
    fn bytes(self) -> &'static [u8] {
        match self {
            Sequence::Cdata => &[0x43, 0x44, 0x41, 0x54, 0x41, 0x5b],
            Sequence::CdataEnd => &[0x5d, 0x5d, 0x3e],
            Sequence::CommentEnd => &[0x2d, 0x2d, 0x3e],
            Sequence::ScriptEnd => &[0x3c, 0x2f, 0x73, 0x63, 0x72, 0x69, 0x70, 0x74],
            Sequence::StyleEnd => &[0x3c, 0x2f, 0x73, 0x74, 0x79, 0x6c, 0x65],
            Sequence::TitleEnd => &[0x3c, 0x2f, 0x74, 0x69, 0x74, 0x6c, 0x65],
        }
    }
}

/// Callbacks the tokenizer invokes (htmlparser2 `Callbacks`).
pub(super) trait TokenSink {
    fn input(&self) -> &[u8];
    fn ontext(&mut self, start: isize, end: isize);
    fn ontextentity(&mut self, cp: u32);
    fn onopentagname(&mut self, start: isize, end: isize);
    fn onopentagend(&mut self, end: isize);
    fn onselfclosingtag(&mut self, end: isize);
    fn onclosetag(&mut self, start: isize, end: isize);
    fn onattribname(&mut self, start: isize, end: isize);
    fn onattribdata(&mut self, start: isize, end: isize);
    fn onattribentity(&mut self, cp: u32);
    fn onattribend(&mut self, quote: QuoteType, end: isize);
    fn oncomment(&mut self, start: isize, end: isize, offset: isize);
    fn oncdata(&mut self, start: isize, end: isize, offset: isize);
    fn ondeclaration(&mut self, start: isize, end: isize);
    fn onprocessinginstruction(&mut self, start: isize, end: isize);
    fn onend(&mut self);
}

pub(super) struct Tokenizer {
    state: State,
    /// End (exclusive, global index) of the data written so far.
    end: isize,
    section_start: isize,
    index: isize,
    base_state: State,
    is_special: bool,
    running: bool,
    current_sequence: Sequence,
    sequence_index: usize,
    trie_index: i64,
    trie_current: u16,
    entity_result: u64,
    entity_excess: isize,
}

impl Tokenizer {
    pub(super) fn new() -> Self {
        Tokenizer {
            state: State::Text,
            end: 0,
            section_start: 0,
            index: 0,
            base_state: State::Text,
            is_special: false,
            running: true,
            current_sequence: Sequence::Cdata,
            sequence_index: 0,
            trie_index: 0,
            trie_current: 0,
            entity_result: 0,
            entity_excess: 0,
        }
    }

    /// Make the input available up to `end` (global, exclusive) and parse it.
    pub(super) fn write<S: TokenSink>(&mut self, end: isize, sink: &mut S) {
        self.end = end;
        self.parse(sink);
    }

    pub(super) fn end<S: TokenSink>(&mut self, sink: &mut S) {
        if self.running {
            self.finish(sink);
        }
    }

    fn char_at<S: TokenSink>(&self, sink: &S, index: isize) -> u8 {
        sink.input()[index as usize]
    }

    fn state_text<S: TokenSink>(&mut self, c: u8, sink: &mut S) {
        if c == LT {
            if self.index > self.section_start {
                sink.ontext(self.section_start, self.index);
            }
            self.state = State::BeforeTagName;
            self.section_start = self.index;
        } else if c == AMP {
            self.state = State::BeforeEntity;
        }
    }

    fn cleanup<S: TokenSink>(&mut self, sink: &mut S) {
        if self.running && self.section_start != self.index {
            if self.state == State::Text
                || (self.state == State::InSpecialTag && self.sequence_index == 0)
            {
                sink.ontext(self.section_start, self.index);
                self.section_start = self.index;
            } else if self.state == State::InAttributeValueDq
                || self.state == State::InAttributeValueSq
                || self.state == State::InAttributeValueNq
            {
                sink.onattribdata(self.section_start, self.index);
                self.section_start = self.index;
            }
        }
    }

    fn should_continue(&self) -> bool {
        self.index < self.end && self.running
    }

    fn parse<S: TokenSink>(&mut self, sink: &mut S) {
        while self.should_continue() {
            if self.state == State::Text {
                // `stateText` only reacts to `<` and `&`; skip everything else in bulk.
                let start = self.index as usize;
                let end = self.end as usize;
                match sink.input()[start..end]
                    .iter()
                    .position(|&c| c == LT || c == AMP)
                {
                    Some(offset) => self.index = (start + offset) as isize,
                    None => {
                        self.index = self.end;
                        break;
                    }
                }
            }
            let c = self.char_at(sink, self.index);
            match self.state {
                State::Text => self.state_text(c, sink),
                State::SpecialStartSequence => self.state_special_start_sequence(c, sink),
                State::InSpecialTag => self.state_in_special_tag(c, sink),
                State::CdataSequence => self.state_cdata_sequence(c, sink),
                State::InAttributeValueDq => self.handle_in_attribute_value(c, DOUBLE_QUOTE, sink),
                State::InAttributeName => self.state_in_attribute_name(c, sink),
                State::InCommentLike => self.state_in_comment_like(c, sink),
                State::InSpecialComment => self.state_in_special_comment(c, sink),
                State::BeforeAttributeName => self.state_before_attribute_name(c, sink),
                State::InTagName => self.state_in_tag_name(c, sink),
                State::InClosingTagName => self.state_in_closing_tag_name(c, sink),
                State::BeforeTagName => self.state_before_tag_name(c, sink),
                State::AfterAttributeName => self.state_after_attribute_name(c, sink),
                State::InAttributeValueSq => self.handle_in_attribute_value(c, SINGLE_QUOTE, sink),
                State::BeforeAttributeValue => self.state_before_attribute_value(c, sink),
                State::BeforeClosingTagName => self.state_before_closing_tag_name(c),
                State::AfterClosingTagName => self.state_after_closing_tag_name(c, sink),
                State::BeforeSpecialS => self.state_before_special_s(c, sink),
                State::InAttributeValueNq => self.state_in_attribute_value_no_quotes(c, sink),
                State::InSelfClosingTag => self.state_in_self_closing_tag(c, sink),
                State::InDeclaration => self.state_in_declaration(c, sink),
                State::BeforeDeclaration => self.state_before_declaration(c),
                State::BeforeComment => self.state_before_comment(c),
                State::InProcessingInstruction => self.state_in_processing_instruction(c, sink),
                State::InNamedEntity => self.state_in_named_entity(c, sink),
                State::BeforeEntity => self.state_before_entity(c, sink),
                State::InHexEntity => self.state_in_hex_entity(c, sink),
                State::InNumericEntity => self.state_in_numeric_entity(c, sink),
                State::BeforeNumericEntity => self.state_before_numeric_entity(c, sink),
            }
            self.index += 1;
        }
        self.cleanup(sink);
    }

    fn finish<S: TokenSink>(&mut self, sink: &mut S) {
        if self.state == State::InNamedEntity {
            self.emit_named_entity(sink);
        }
        if self.section_start < self.index {
            self.handle_trailing_data(sink);
        }
        sink.onend();
    }

    fn handle_trailing_data<S: TokenSink>(&mut self, sink: &mut S) {
        let end_index = self.end;
        if self.state == State::InCommentLike {
            if self.current_sequence == Sequence::CdataEnd {
                sink.oncdata(self.section_start, end_index, 0);
            } else {
                sink.oncomment(self.section_start, end_index, 0);
            }
        } else if (self.state == State::InNumericEntity || self.state == State::InHexEntity)
            && self.allow_legacy_entity()
        {
            self.emit_numeric_entity(false, sink);
        } else if matches!(
            self.state,
            State::InTagName
                | State::BeforeAttributeName
                | State::BeforeAttributeValue
                | State::AfterAttributeName
                | State::InAttributeName
                | State::InAttributeValueSq
                | State::InAttributeValueDq
                | State::InAttributeValueNq
                | State::InClosingTagName
        ) {
            // Signals that the tag should be ignored.
        } else {
            sink.ontext(self.section_start, end_index);
        }
    }

    fn emit_partial<S: TokenSink>(&mut self, start: isize, end_index: isize, sink: &mut S) {
        if self.base_state != State::Text && self.base_state != State::InSpecialTag {
            sink.onattribdata(start, end_index);
        } else {
            sink.ontext(start, end_index);
        }
    }

    fn emit_code_point<S: TokenSink>(&mut self, cp: u32, sink: &mut S) {
        if self.base_state != State::Text && self.base_state != State::InSpecialTag {
            sink.onattribentity(cp);
        } else {
            sink.ontextentity(cp);
        }
    }
}

mod entity;
mod markup;
mod tag;
