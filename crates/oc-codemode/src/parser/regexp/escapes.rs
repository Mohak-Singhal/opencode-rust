//! Escapes: atom and character escapes, back-references, unicode escapes, and unicode property expressions.

use super::{
    BACKSLASH, CharSet, R, State, in_sorted, is_character_class_escape, is_control_letter,
    is_decimal_digit, is_unicode_property_name_character, is_unicode_property_value_character,
    is_valid_unicode, raise,
};
use crate::parser::unicode_data::{
    BINARY_PROPERTIES, BINARY_PROPERTIES_OF_STRINGS, GENERAL_CATEGORY_VALUES, SCRIPT_VALUES,
};

impl State<'_> {
    pub(super) fn eat_atom_escape(&mut self) -> R<bool> {
        if self.eat_back_reference()
            || self.eat_character_class_escape()? != CharSet::None
            || self.eat_character_escape()?
            || (self.switch_n && self.eat_k_group_name()?)
        {
            return Ok(true);
        }
        if self.switch_u {
            // Make the same message as V8.
            if self.current() == 0x63 {
                return raise("Invalid unicode escape");
            }
            return raise("Invalid escape");
        }
        Ok(false)
    }

    fn eat_back_reference(&mut self) -> bool {
        let start = self.pos;
        if self.eat_decimal_escape() {
            let n = self.last_int_value;
            if self.switch_u {
                if n > self.max_back_reference {
                    self.max_back_reference = n;
                }
                return true;
            }
            if n <= self.num_capturing_parens as f64 {
                return true;
            }
            self.pos = start;
        }
        false
    }

    fn eat_k_group_name(&mut self) -> R<bool> {
        if self.eat(0x6b) {
            if self.eat_group_name()? {
                self.back_reference_names
                    .push(self.last_string_value.clone());
                return Ok(true);
            }
            return raise("Invalid named reference");
        }
        Ok(false)
    }

    pub(super) fn eat_character_escape(&mut self) -> R<bool> {
        Ok(self.eat_control_escape()
            || self.eat_c_control_letter()
            || self.eat_zero()
            || self.eat_hex_escape_sequence()?
            || self.eat_regexp_unicode_escape_sequence(false)?
            || (!self.switch_u && self.eat_legacy_octal_escape_sequence())
            || self.eat_identity_escape())
    }

    fn eat_c_control_letter(&mut self) -> bool {
        let start = self.pos;
        if self.eat(0x63) {
            if self.eat_control_letter() {
                return true;
            }
            self.pos = start;
        }
        false
    }

    fn eat_zero(&mut self) -> bool {
        if self.current() == 0x30 && !is_decimal_digit(self.lookahead()) {
            self.last_int_value = 0.0;
            self.advance();
            return true;
        }
        false
    }

    fn eat_control_escape(&mut self) -> bool {
        let value = match self.current() {
            0x74 => 0x09,
            0x6e => 0x0a,
            0x76 => 0x0b,
            0x66 => 0x0c,
            0x72 => 0x0d,
            _ => return false,
        };
        self.last_int_value = value as f64;
        self.advance();
        true
    }

    fn eat_control_letter(&mut self) -> bool {
        let ch = self.current();
        if is_control_letter(ch) {
            self.last_int_value = (ch % 0x20) as f64;
            self.advance();
            return true;
        }
        false
    }

    pub(super) fn eat_regexp_unicode_escape_sequence(&mut self, force_u: bool) -> R<bool> {
        let start = self.pos;
        let switch_u = force_u || self.switch_u;
        if self.eat(0x75) {
            if self.eat_fixed_hex_digits(4) {
                let lead = self.last_int_value;
                if switch_u && (0xd800 as f64..=0xdbff as f64).contains(&lead) {
                    let lead_surrogate_end = self.pos;
                    if self.eat(BACKSLASH) && self.eat(0x75) && self.eat_fixed_hex_digits(4) {
                        let trail = self.last_int_value;
                        if (0xdc00 as f64..=0xdfff as f64).contains(&trail) {
                            self.last_int_value = (lead - 0xd800 as f64) * 0x400 as f64
                                + (trail - 0xdc00 as f64)
                                + 0x10000 as f64;
                            return Ok(true);
                        }
                    }
                    self.pos = lead_surrogate_end;
                    self.last_int_value = lead;
                }
                return Ok(true);
            }
            if switch_u
                && self.eat(0x7b)
                && self.eat_hex_digits()
                && self.eat(0x7d)
                && is_valid_unicode(self.last_int_value)
            {
                return Ok(true);
            }
            if switch_u {
                return raise("Invalid unicode escape");
            }
            self.pos = start;
        }
        Ok(false)
    }

    fn eat_identity_escape(&mut self) -> bool {
        if self.switch_u {
            if self.eat_syntax_character() {
                return true;
            }
            if self.eat(0x2f) {
                self.last_int_value = 0x2f as f64;
                return true;
            }
            return false;
        }
        let ch = self.current();
        if ch != 0x63 && (!self.switch_n || ch != 0x6b) {
            self.last_int_value = ch as f64;
            self.advance();
            return true;
        }
        false
    }

    fn eat_decimal_escape(&mut self) -> bool {
        self.last_int_value = 0.0;
        let mut ch = self.current();
        if (0x31..=0x39).contains(&ch) {
            loop {
                self.last_int_value = 10.0 * self.last_int_value + (ch - 0x30) as f64;
                self.advance();
                ch = self.current();
                if !is_decimal_digit(ch) {
                    break;
                }
            }
            return true;
        }
        false
    }

    pub(super) fn eat_character_class_escape(&mut self) -> R<CharSet> {
        let ch = self.current();
        if is_character_class_escape(ch) {
            self.last_int_value = -1.0;
            self.advance();
            return Ok(CharSet::Ok);
        }
        if self.switch_u && (ch == 0x50 || ch == 0x70) {
            let negate = ch == 0x50;
            self.last_int_value = -1.0;
            self.advance();
            if self.eat(0x7b) {
                let result = self.eat_unicode_property_value_expression()?;
                if result != CharSet::None && self.eat(0x7d) {
                    if negate && result == CharSet::String {
                        return raise("Invalid property name");
                    }
                    return Ok(result);
                }
            }
            return raise("Invalid property name");
        }
        Ok(CharSet::None)
    }

    fn eat_unicode_property_value_expression(&mut self) -> R<CharSet> {
        let start = self.pos;

        // UnicodePropertyName `=` UnicodePropertyValue
        if self.eat_unicode_property_name() && self.eat(0x3d) {
            let name = std::mem::take(&mut self.last_string_value);
            if self.eat_unicode_property_value() {
                Self::validate_unicode_property_name_and_value(&name, &self.last_string_value)?;
                return Ok(CharSet::Ok);
            }
        }
        self.pos = start;

        // LoneUnicodePropertyNameOrValue
        if self.eat_unicode_property_value() {
            return self.validate_unicode_property_name_or_value(&self.last_string_value);
        }
        Ok(CharSet::None)
    }

    fn validate_unicode_property_name_and_value(name: &str, value: &str) -> R<()> {
        let values = match name {
            "General_Category" | "gc" => GENERAL_CATEGORY_VALUES,
            "Script" | "sc" | "Script_Extensions" | "scx" => SCRIPT_VALUES,
            _ => return raise("Invalid property name"),
        };
        if !in_sorted(values, value) {
            return raise("Invalid property value");
        }
        Ok(())
    }

    fn validate_unicode_property_name_or_value(&self, name_or_value: &str) -> R<CharSet> {
        if in_sorted(BINARY_PROPERTIES, name_or_value) {
            return Ok(CharSet::Ok);
        }
        if self.switch_v && in_sorted(BINARY_PROPERTIES_OF_STRINGS, name_or_value) {
            return Ok(CharSet::String);
        }
        raise("Invalid property name")
    }

    fn eat_unicode_property_name(&mut self) -> bool {
        self.last_string_value.clear();
        loop {
            let ch = self.current();
            if !is_unicode_property_name_character(ch) {
                break;
            }
            self.last_string_value.push(ch as u8 as char);
            self.advance();
        }
        !self.last_string_value.is_empty()
    }

    fn eat_unicode_property_value(&mut self) -> bool {
        self.last_string_value.clear();
        loop {
            let ch = self.current();
            if !is_unicode_property_value_character(ch) {
                break;
            }
            self.last_string_value.push(ch as u8 as char);
            self.advance();
        }
        !self.last_string_value.is_empty()
    }
}
