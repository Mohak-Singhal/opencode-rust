//! Regular expression literal validation (acorn's `regexp.js`), for `ecmaVersion: "latest"`.
//!
//! This mirrors acorn's recursive-descent validator function by function, so it accepts exactly the patterns acorn
//! accepts and reports the same first error. Like acorn, it works on UTF-16 code units and only combines surrogate
//! pairs into code points in unicode (`u`/`v`) mode or where acorn forces it.
//!
//! Integer values (`lastIntValue`, quantifier bounds, back-reference numbers) are `f64` because acorn computes them
//! with JavaScript numbers, and long digit runs lose precision or overflow to `Infinity` the same way here.

use super::chars::{is_identifier_char, is_identifier_start};
use super::unicode_data::{
    BINARY_PROPERTIES, BINARY_PROPERTIES_OF_STRINGS, GENERAL_CATEGORY_VALUES, SCRIPT_VALUES,
};
use std::collections::HashMap;

mod classes;
mod escapes;
mod pattern;

type R<T> = Result<T, String>;

/// Validates the pattern of a regex literal whose flags were already validated (valid flag chars, no duplicates, not
/// both `u` and `v`).
///
/// Returns `Err(msg)` where `msg` is the text acorn appends after `"Invalid regular expression: /<source>/: "`.
pub(super) fn validate_regexp_pattern(source: &[u16], flags: &str) -> Result<(), String> {
    let unicode_sets = flags.contains('v');
    let unicode = flags.contains('u');
    let mut state = State {
        src: source,
        switch_u: unicode_sets || unicode,
        switch_v: unicode_sets,
        switch_n: unicode_sets || unicode,
        pos: 0,
        last_int_value: 0.0,
        last_string_value: String::new(),
        last_assertion_is_quantifiable: false,
        num_capturing_parens: 0,
        max_back_reference: 0.0,
        group_names: HashMap::new(),
        back_reference_names: Vec::new(),
        branch_id: None,
        branches: Vec::new(),
    };
    state.pattern()?;
    // The goal symbol is `Pattern[~U, ~N]`; if the pattern has a group name, reparse with `Pattern[~U, +N]`.
    if !state.switch_n && !state.group_names.is_empty() {
        state.switch_n = true;
        state.pattern()?;
    }
    Ok(())
}

/// What a character-set construct can match (acorn's `CharSetNone` / `CharSetOk` / `CharSetString`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CharSet {
    /// Nothing parsed (acorn's falsy `0` / `null`).
    None,
    /// Parsed, cannot contain strings.
    Ok,
    /// Parsed, can contain strings.
    String,
}

/// A branch of a disjunction (acorn's `BranchID`), stored in an arena and compared by index.
#[derive(Debug, Clone, Copy)]
struct Branch {
    parent: Option<usize>,
    /// Identifies this set of sibling branches.
    base: usize,
}

/// acorn's `RegExpValidationState`.
struct State<'a> {
    src: &'a [u16],
    switch_u: bool,
    switch_v: bool,
    switch_n: bool,
    pos: usize,
    last_int_value: f64,
    last_string_value: String,
    last_assertion_is_quantifiable: bool,
    num_capturing_parens: u32,
    max_back_reference: f64,
    /// Group name to the branches it was declared in.
    group_names: HashMap<String, Vec<usize>>,
    back_reference_names: Vec<String>,
    branch_id: Option<usize>,
    branches: Vec<Branch>,
}

const BACKSLASH: i64 = 0x5c;

fn raise<T>(message: &str) -> R<T> {
    Err(message.to_owned())
}

fn is_syntax_character(ch: i64) -> bool {
    ch == 0x24
        || (0x28..=0x2b).contains(&ch)
        || ch == 0x2e
        || ch == 0x3f
        || (0x5b..=0x5e).contains(&ch)
        || (0x7b..=0x7d).contains(&ch)
}

fn is_regular_expression_modifier(ch: i64) -> bool {
    ch == 0x69 || ch == 0x6d || ch == 0x73
}

fn ident_code(ch: f64) -> Option<u32> {
    (ch >= 0.0 && ch <= u32::MAX as f64).then_some(ch as u32)
}

fn is_regexp_identifier_start(ch: f64) -> bool {
    ident_code(ch).is_some_and(|c| is_identifier_start(c, true)) || ch == 36.0 || ch == 95.0
}

fn is_regexp_identifier_part(ch: f64) -> bool {
    ident_code(ch).is_some_and(|c| is_identifier_char(c, true))
        || ch == 36.0
        || ch == 95.0
        || ch == 0x200c as f64
        || ch == 0x200d as f64
}

fn is_control_letter(ch: i64) -> bool {
    (0x41..=0x5a).contains(&ch) || (0x61..=0x7a).contains(&ch)
}

fn is_valid_unicode(ch: f64) -> bool {
    (0.0..=0x10ffff as f64).contains(&ch)
}

fn is_character_class_escape(ch: i64) -> bool {
    matches!(ch, 0x64 | 0x44 | 0x73 | 0x53 | 0x77 | 0x57)
}

fn is_unicode_property_name_character(ch: i64) -> bool {
    is_control_letter(ch) || ch == 0x5f
}

fn is_unicode_property_value_character(ch: i64) -> bool {
    is_unicode_property_name_character(ch) || is_decimal_digit(ch)
}

fn is_class_set_reserved_double_punctuator_character(ch: i64) -> bool {
    ch == 0x21
        || (0x23..=0x26).contains(&ch)
        || (0x2a..=0x2c).contains(&ch)
        || ch == 0x2e
        || (0x3a..=0x40).contains(&ch)
        || ch == 0x5e
        || ch == 0x60
        || ch == 0x7e
}

fn is_class_set_syntax_character(ch: i64) -> bool {
    ch == 0x28
        || ch == 0x29
        || ch == 0x2d
        || ch == 0x2f
        || (0x5b..=0x5d).contains(&ch)
        || (0x7b..=0x7d).contains(&ch)
}

fn is_class_set_reserved_punctuator(ch: i64) -> bool {
    matches!(
        ch,
        0x21 | 0x23 | 0x25 | 0x26 | 0x2c | 0x2d | 0x3a..=0x3e | 0x40 | 0x60 | 0x7e
    )
}

fn is_decimal_digit(ch: i64) -> bool {
    (0x30..=0x39).contains(&ch)
}

fn is_hex_digit(ch: i64) -> bool {
    (0x30..=0x39).contains(&ch) || (0x41..=0x46).contains(&ch) || (0x61..=0x66).contains(&ch)
}

fn hex_to_int(ch: i64) -> f64 {
    (if (0x41..=0x46).contains(&ch) {
        10 + (ch - 0x41)
    } else if (0x61..=0x66).contains(&ch) {
        10 + (ch - 0x61)
    } else {
        ch - 0x30
    }) as f64
}

fn is_octal_digit(ch: i64) -> bool {
    (0x30..=0x37).contains(&ch)
}

fn in_sorted(list: &[&str], word: &str) -> bool {
    list.binary_search(&word).is_ok()
}

fn push_code_point(s: &mut String, ch: f64) {
    s.push(char::from_u32(ch as u32).unwrap_or(char::REPLACEMENT_CHARACTER));
}

impl State<'_> {
    // ## Cursor helpers

    /// The code unit at `i`, or (in unicode mode or when `force_u`) the code point of a surrogate pair; `-1` at the
    /// end.
    fn at(&self, i: usize, force_u: bool) -> i64 {
        let l = self.src.len();
        if i >= l {
            return -1;
        }
        let c = self.src[i] as i64;
        if !(force_u || self.switch_u) || c <= 0xd7ff || c >= 0xe000 || i + 1 >= l {
            return c;
        }
        let next = self.src[i + 1] as i64;
        if (0xdc00..=0xdfff).contains(&next) {
            (c << 10) + next - 0x35fdc00
        } else {
            c
        }
    }

    fn next_index(&self, i: usize, force_u: bool) -> usize {
        let l = self.src.len();
        if i >= l {
            return l;
        }
        let c = self.src[i];
        if !(force_u || self.switch_u) || c <= 0xd7ff || c >= 0xe000 || i + 1 >= l {
            return i + 1;
        }
        let next = self.src[i + 1];
        if !(0xdc00..=0xdfff).contains(&next) {
            i + 1
        } else {
            i + 2
        }
    }

    fn current(&self) -> i64 {
        self.at(self.pos, false)
    }

    fn current_u(&self, force_u: bool) -> i64 {
        self.at(self.pos, force_u)
    }

    fn lookahead(&self) -> i64 {
        self.at(self.next_index(self.pos, false), false)
    }

    fn advance(&mut self) {
        self.pos = self.next_index(self.pos, false);
    }

    fn advance_u(&mut self, force_u: bool) {
        self.pos = self.next_index(self.pos, force_u);
    }

    fn eat(&mut self, ch: i64) -> bool {
        if self.current() == ch {
            self.advance();
            true
        } else {
            false
        }
    }

    fn eat_chars(&mut self, chs: &[i64]) -> bool {
        let mut pos = self.pos;
        for &ch in chs {
            let current = self.at(pos, false);
            if current == -1 || current != ch {
                return false;
            }
            pos = self.next_index(pos, false);
        }
        self.pos = pos;
        true
    }

    // ## Branch tracking

    fn new_branch(&mut self, parent: Option<usize>, base: Option<usize>) -> usize {
        let id = self.branches.len();
        self.branches.push(Branch {
            parent,
            base: base.unwrap_or(id),
        });
        id
    }

    /// acorn's `BranchID.prototype.separatedFrom`.
    fn separated_from(&self, this: usize, alt: usize) -> bool {
        let mut s = Some(this);
        while let Some(si) = s {
            let mut o = Some(alt);
            while let Some(oi) = o {
                if self.branches[si].base == self.branches[oi].base && si != oi {
                    return true;
                }
                o = self.branches[oi].parent;
            }
            s = self.branches[si].parent;
        }
        false
    }
}
