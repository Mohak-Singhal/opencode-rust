//! The pattern grammar: disjunctions, terms, assertions, quantifiers, atoms, groups, and group names.

use super::{
    BACKSLASH, R, State, is_regexp_identifier_part, is_regexp_identifier_start,
    is_regular_expression_modifier, is_syntax_character, push_code_point, raise,
};

impl State<'_> {
    pub(super) fn pattern(&mut self) -> R<()> {
        self.pos = 0;
        self.last_int_value = 0.0;
        self.last_string_value.clear();
        self.last_assertion_is_quantifiable = false;
        self.num_capturing_parens = 0;
        self.max_back_reference = 0.0;
        self.group_names.clear();
        self.back_reference_names.clear();
        self.branch_id = None;

        self.disjunction()?;

        if self.pos != self.src.len() {
            // Make the same messages as V8.
            if self.eat(0x29) {
                return raise("Unmatched ')'");
            }
            if self.eat(0x5d) || self.eat(0x7d) {
                return raise("Lone quantifier brackets");
            }
        }
        if self.max_back_reference > self.num_capturing_parens as f64 {
            return raise("Invalid escape");
        }
        for name in &self.back_reference_names {
            if !self.group_names.contains_key(name) {
                return raise("Invalid named capture referenced");
            }
        }
        Ok(())
    }

    fn disjunction(&mut self) -> R<()> {
        let id = self.new_branch(self.branch_id, None);
        self.branch_id = Some(id);
        self.alternative()?;
        while self.eat(0x7c) {
            let cur = self.branches[self.branch_id.expect("inside a disjunction")];
            let sibling = self.new_branch(cur.parent, Some(cur.base));
            self.branch_id = Some(sibling);
            self.alternative()?;
        }
        self.branch_id = self.branches[self.branch_id.expect("inside a disjunction")].parent;

        // Make the same message as V8.
        if self.eat_quantifier(true)? {
            return raise("Nothing to repeat");
        }
        if self.eat(0x7b) {
            return raise("Lone quantifier brackets");
        }
        Ok(())
    }

    fn alternative(&mut self) -> R<()> {
        while self.pos < self.src.len() && self.eat_term()? {}
        Ok(())
    }

    fn eat_term(&mut self) -> R<bool> {
        if self.eat_assertion()? {
            // `QuantifiableAssertion Quantifier`.
            if self.last_assertion_is_quantifiable && self.eat_quantifier(false)? && self.switch_u {
                return raise("Invalid quantifier");
            }
            return Ok(true);
        }
        let atom = if self.switch_u {
            self.eat_atom()?
        } else {
            self.eat_extended_atom()?
        };
        if atom {
            self.eat_quantifier(false)?;
            return Ok(true);
        }
        Ok(false)
    }

    fn eat_assertion(&mut self) -> R<bool> {
        let start = self.pos;
        self.last_assertion_is_quantifiable = false;

        // ^, $
        if self.eat(0x5e) || self.eat(0x24) {
            return Ok(true);
        }

        // \b \B
        if self.eat(BACKSLASH) {
            if self.eat(0x42) || self.eat(0x62) {
                return Ok(true);
            }
            self.pos = start;
        }

        // Lookahead / lookbehind.
        if self.eat(0x28) && self.eat(0x3f) {
            let lookbehind = self.eat(0x3c);
            if self.eat(0x3d) || self.eat(0x21) {
                self.disjunction()?;
                if !self.eat(0x29) {
                    return raise("Unterminated group");
                }
                self.last_assertion_is_quantifiable = !lookbehind;
                return Ok(true);
            }
        }

        self.pos = start;
        Ok(false)
    }

    fn eat_quantifier(&mut self, no_error: bool) -> R<bool> {
        if self.eat_quantifier_prefix(no_error)? {
            self.eat(0x3f);
            return Ok(true);
        }
        Ok(false)
    }

    fn eat_quantifier_prefix(&mut self, no_error: bool) -> R<bool> {
        Ok(self.eat(0x2a)
            || self.eat(0x2b)
            || self.eat(0x3f)
            || self.eat_braced_quantifier(no_error)?)
    }

    fn eat_braced_quantifier(&mut self, no_error: bool) -> R<bool> {
        let start = self.pos;
        if self.eat(0x7b) {
            let mut max = -1.0;
            if self.eat_decimal_digits() {
                let min = self.last_int_value;
                if self.eat(0x2c) && self.eat_decimal_digits() {
                    max = self.last_int_value;
                }
                if self.eat(0x7d) {
                    if max != -1.0 && max < min && !no_error {
                        return raise("numbers out of order in {} quantifier");
                    }
                    return Ok(true);
                }
            }
            if self.switch_u && !no_error {
                return raise("Incomplete quantifier");
            }
            self.pos = start;
        }
        Ok(false)
    }

    fn eat_atom(&mut self) -> R<bool> {
        Ok(self.eat_pattern_characters()
            || self.eat(0x2e)
            || self.eat_reverse_solidus_atom_escape()?
            || self.eat_character_class()?
            || self.eat_uncapturing_group()?
            || self.eat_capturing_group()?)
    }

    fn eat_reverse_solidus_atom_escape(&mut self) -> R<bool> {
        let start = self.pos;
        if self.eat(BACKSLASH) {
            if self.eat_atom_escape()? {
                return Ok(true);
            }
            self.pos = start;
        }
        Ok(false)
    }

    fn eat_uncapturing_group(&mut self) -> R<bool> {
        let start = self.pos;
        if self.eat(0x28) {
            if self.eat(0x3f) {
                let add = self.eat_modifiers();
                let has_hyphen = self.eat(0x2d);
                if !add.is_empty() || has_hyphen {
                    for (i, m) in add.char_indices() {
                        if add[i + 1..].contains(m) {
                            return raise("Duplicate regular expression modifiers");
                        }
                    }
                    if has_hyphen {
                        let remove = self.eat_modifiers();
                        if add.is_empty() && remove.is_empty() && self.current() == 0x3a {
                            return raise("Invalid regular expression modifiers");
                        }
                        for (i, m) in remove.char_indices() {
                            if remove[i + 1..].contains(m) || add.contains(m) {
                                return raise("Duplicate regular expression modifiers");
                            }
                        }
                    }
                }
                if self.eat(0x3a) {
                    self.disjunction()?;
                    if self.eat(0x29) {
                        return Ok(true);
                    }
                    return raise("Unterminated group");
                }
            }
            self.pos = start;
        }
        Ok(false)
    }

    fn eat_capturing_group(&mut self) -> R<bool> {
        if self.eat(0x28) {
            self.group_specifier()?;
            self.disjunction()?;
            if self.eat(0x29) {
                self.num_capturing_parens += 1;
                return Ok(true);
            }
            return raise("Unterminated group");
        }
        Ok(false)
    }

    fn eat_modifiers(&mut self) -> String {
        let mut modifiers = String::new();
        loop {
            let ch = self.current();
            if ch == -1 || !is_regular_expression_modifier(ch) {
                break;
            }
            modifiers.push(ch as u8 as char);
            self.advance();
        }
        modifiers
    }

    fn eat_extended_atom(&mut self) -> R<bool> {
        Ok(self.eat(0x2e)
            || self.eat_reverse_solidus_atom_escape()?
            || self.eat_character_class()?
            || self.eat_uncapturing_group()?
            || self.eat_capturing_group()?
            || self.eat_invalid_braced_quantifier()?
            || self.eat_extended_pattern_character())
    }

    fn eat_invalid_braced_quantifier(&mut self) -> R<bool> {
        if self.eat_braced_quantifier(true)? {
            return raise("Nothing to repeat");
        }
        Ok(false)
    }

    pub(super) fn eat_syntax_character(&mut self) -> bool {
        let ch = self.current();
        if is_syntax_character(ch) {
            self.last_int_value = ch as f64;
            self.advance();
            return true;
        }
        false
    }

    fn eat_pattern_characters(&mut self) -> bool {
        let start = self.pos;
        loop {
            let ch = self.current();
            if ch == -1 || is_syntax_character(ch) {
                break;
            }
            self.advance();
        }
        self.pos != start
    }

    fn eat_extended_pattern_character(&mut self) -> bool {
        let ch = self.current();
        if ch != -1
            && ch != 0x24
            && !(0x28..=0x2b).contains(&ch)
            && ch != 0x2e
            && ch != 0x3f
            && ch != 0x5b
            && ch != 0x5e
            && ch != 0x7c
        {
            self.advance();
            return true;
        }
        false
    }

    fn group_specifier(&mut self) -> R<()> {
        if self.eat(0x3f) {
            if !self.eat_group_name()? {
                return raise("Invalid group");
            }
            let branch = self.branch_id.expect("inside a disjunction");
            if let Some(known) = self.group_names.get(&self.last_string_value) {
                for &alt in known {
                    if !self.separated_from(alt, branch) {
                        return raise("Duplicate capture group name");
                    }
                }
            }
            self.group_names
                .entry(self.last_string_value.clone())
                .or_default()
                .push(branch);
        }
        Ok(())
    }

    pub(super) fn eat_group_name(&mut self) -> R<bool> {
        self.last_string_value.clear();
        if self.eat(0x3c) {
            if self.eat_regexp_identifier_name()? && self.eat(0x3e) {
                return Ok(true);
            }
            return raise("Invalid capture group name");
        }
        Ok(false)
    }

    fn eat_regexp_identifier_name(&mut self) -> R<bool> {
        self.last_string_value.clear();
        if self.eat_regexp_identifier_start()? {
            push_code_point(&mut self.last_string_value, self.last_int_value);
            while self.eat_regexp_identifier_part()? {
                push_code_point(&mut self.last_string_value, self.last_int_value);
            }
            return Ok(true);
        }
        Ok(false)
    }

    fn eat_regexp_identifier_start(&mut self) -> R<bool> {
        let start = self.pos;
        let mut ch = self.current_u(true) as f64;
        self.advance_u(true);
        if ch == BACKSLASH as f64 && self.eat_regexp_unicode_escape_sequence(true)? {
            ch = self.last_int_value;
        }
        if is_regexp_identifier_start(ch) {
            self.last_int_value = ch;
            return Ok(true);
        }
        self.pos = start;
        Ok(false)
    }

    fn eat_regexp_identifier_part(&mut self) -> R<bool> {
        let start = self.pos;
        let mut ch = self.current_u(true) as f64;
        self.advance_u(true);
        if ch == BACKSLASH as f64 && self.eat_regexp_unicode_escape_sequence(true)? {
            ch = self.last_int_value;
        }
        if is_regexp_identifier_part(ch) {
            self.last_int_value = ch;
            return Ok(true);
        }
        self.pos = start;
        Ok(false)
    }
}
