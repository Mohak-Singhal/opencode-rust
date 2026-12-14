//! `localeCompare`: sort keys approximating the ICU root collation JSC uses.

use unicode_normalization::UnicodeNormalization;

use super::units::{Run, runs};

/// Characters the root collation ignores entirely.
fn is_ignorable(cp: u32) -> bool {
    matches!(cp, 0x00..=0x08 | 0x0E..=0x1F | 0x7F..=0x84 | 0x86..=0x9F | 0xAD | 0x200B..=0x200F | 0x2060 | 0xFEFF)
}

/// Whitespace, punctuation, and symbols in their root-collation order (ahead of digits and letters), as
/// (code point, primary, tertiary): `‘` and `’` differ from `'` only at the tertiary level, for example.
const VARIABLE_ORDER: &[(u32, u32, u32)] = &[
    (0x9, 0, 0),
    (0xa, 1, 0),
    (0xb, 2, 0),
    (0xc, 3, 0),
    (0xd, 4, 0),
    (0x85, 5, 0),
    (0x2028, 6, 0),
    (0x2029, 7, 0),
    (0x20, 8, 0),
    (0x3000, 8, 1),
    (0x1680, 8, 2),
    (0x2000, 8, 2),
    (0x205f, 8, 2),
    (0xa0, 8, 3),
    (0x202f, 8, 3),
    (0x5f, 9, 0),
    (0x2d, 10, 0),
    (0x2013, 11, 0),
    (0x2014, 12, 0),
    (0x301c, 13, 0),
    (0x30fb, 14, 0),
    (0x2c, 15, 0),
    (0x3001, 16, 0),
    (0x3b, 17, 0),
    (0x3a, 18, 0),
    (0x21, 19, 0),
    (0xa1, 20, 0),
    (0x3f, 21, 0),
    (0xbf, 22, 0),
    (0x203d, 23, 0),
    (0x2e, 24, 0),
    (0x3002, 25, 0),
    (0xb7, 26, 0),
    (0x27, 27, 0),
    (0x2018, 27, 1),
    (0x2019, 27, 2),
    (0x2039, 28, 0),
    (0x203a, 29, 0),
    (0x22, 30, 0),
    (0x201c, 30, 1),
    (0x201d, 30, 2),
    (0xab, 31, 0),
    (0xbb, 32, 0),
    (0x28, 33, 0),
    (0x29, 34, 0),
    (0x5b, 35, 0),
    (0x5d, 36, 0),
    (0x7b, 37, 0),
    (0x7d, 38, 0),
    (0x3008, 39, 0),
    (0x3009, 40, 0),
    (0x300a, 41, 0),
    (0x300b, 42, 0),
    (0x300c, 43, 0),
    (0x300d, 44, 0),
    (0x300e, 45, 0),
    (0x300f, 46, 0),
    (0x3010, 47, 0),
    (0x3011, 48, 0),
    (0xa7, 49, 0),
    (0xb6, 50, 0),
    (0x40, 51, 0),
    (0x2a, 52, 0),
    (0x2f, 53, 0),
    (0x5c, 54, 0),
    (0x26, 55, 0),
    (0x23, 56, 0),
    (0x25, 57, 0),
    (0x2030, 58, 0),
    (0x2022, 59, 0),
    (0x2032, 60, 0),
    (0x3003, 61, 0),
    (0x203b, 62, 0),
    (0x60, 63, 0),
    (0xb4, 64, 0),
    (0x2dc, 65, 0),
    (0x5e, 66, 0),
    (0xaf, 67, 0),
    (0x2d8, 68, 0),
    (0x2d9, 69, 0),
    (0xa8, 70, 0),
    (0x2da, 71, 0),
    (0x2dd, 72, 0),
    (0xb8, 73, 0),
    (0x2db, 74, 0),
    (0x2b9, 75, 0),
    (0x2ba, 76, 0),
    (0x2c8, 77, 0),
    (0x2cc, 78, 0),
    (0xb0, 79, 0),
    (0xa9, 80, 0),
    (0xae, 81, 0),
    (0x2190, 82, 0),
    (0x2192, 83, 0),
    (0x2191, 84, 0),
    (0x2193, 85, 0),
    (0x2211, 86, 0),
    (0x2b, 87, 0),
    (0xb1, 88, 0),
    (0xf7, 89, 0),
    (0xd7, 90, 0),
    (0x3c, 91, 0),
    (0x3d, 92, 0),
    (0x3e, 93, 0),
    (0xac, 94, 0),
    (0x7c, 95, 0),
    (0xa6, 96, 0),
    (0x7e, 97, 0),
    (0x2212, 98, 0),
    (0x2044, 99, 0),
    (0x221a, 100, 0),
    (0x221e, 101, 0),
    (0x2264, 102, 0),
    (0x2265, 103, 0),
    (0x2605, 104, 0),
    (0x2606, 105, 0),
    (0x2665, 106, 0),
    (0x2713, 107, 0),
    (0x3012, 108, 0),
    (0x2d0, 109, 0),
    (0x3005, 110, 0),
    (0x30fc, 111, 0),
    (0xa4, 112, 0),
    (0xa2, 113, 0),
    (0x24, 114, 0),
    (0xa3, 115, 0),
    (0xa5, 116, 0),
    (0x20a9, 117, 0),
    (0x20ac, 118, 0),
    (0x20b9, 119, 0),
    (0x20bd, 120, 0),
];

fn variable_entry(cp: u32) -> Option<(u32, u32)> {
    VARIABLE_ORDER
        .iter()
        .find(|(c, _, _)| *c == cp)
        .map(|(_, w, t)| (*w, *t))
}

fn variable_weight(cp: u32) -> Option<u32> {
    variable_entry(cp).map(|(w, _)| w)
}

/// The zero of each run of decimal digits outside ASCII (Arabic-Indic, Devanagari, ...): digits compare equal to
/// their ASCII counterparts.
const DIGIT_ZEROS: &[u32] = &[
    0x660, 0x6F0, 0x7C0, 0x966, 0x9E6, 0xA66, 0xAE6, 0xB66, 0xBE6, 0xC66, 0xCE6, 0xD66, 0xDE6,
    0xE50, 0xED0, 0xF20, 0x1040, 0x1090, 0x17E0, 0x1810, 0x1946, 0x19D0, 0x1A80, 0x1A90, 0x1B50,
    0x1BB0, 0x1C40, 0x1C50, 0xA620, 0xA8D0, 0xA900, 0xA9D0, 0xA9F0, 0xAA50, 0xABF0, 0xFF10,
];

fn digit_value(cp: u32) -> Option<u32> {
    if (0x30..=0x39).contains(&cp) {
        return Some(cp - 0x30);
    }
    DIGIT_ZEROS
        .iter()
        .find(|&&z| (z..z + 10).contains(&cp))
        .map(|z| cp - z)
}

/// Combining marks in their root-collation (secondary) order; marks sharing a weight are listed together.
const MARK_ORDER: &[&[u32]] = &[
    &[0x34F],
    &[0x332],
    &[0x313, 0x343],
    &[0x314],
    &[0x301, 0x341],
    &[0x300, 0x340],
    &[0x306],
    &[0x302],
    &[0x30C],
    &[0x30A],
    &[0x342],
    &[0x308],
    &[0x344],
    &[0x30B],
    &[0x303],
    &[0x307],
    &[0x338],
    &[0x327],
    &[0x328],
    &[0x304],
    &[0x30D, 0x30E],
];

/// Letters with a primary weight of their own right after a Latin letter (`ə` and `ɛ` after `e`, ...).
fn latin_extra(c: char) -> Option<(char, u32)> {
    Some(match c {
        'ə' => ('e', 1),
        'ɛ' => ('e', 2),
        'ı' => ('i', 1),
        'ŋ' => ('n', 1),
        'ɔ' => ('o', 1),
        'ĸ' => ('q', 1),
        'ʃ' => ('s', 1),
        'ʒ' => ('z', 1),
        'þ' => ('z', 2),
        'ʼ' => ('z', 3),
        _ => return None,
    })
}

/// Katakana sort with the matching hiragana (a tertiary difference).
fn is_katakana(cp: u32) -> bool {
    (0x30A1..=0x30F6).contains(&cp)
}

/// Latin letters that are a base letter with a stroke (a secondary difference).
fn stroked(c: char) -> Option<char> {
    Some(match c {
        'ø' => 'o',
        'Ø' => 'O',
        'đ' => 'd',
        'Đ' => 'D',
        'ħ' => 'h',
        'Ħ' => 'H',
        'ł' => 'l',
        'Ł' => 'L',
        'ŧ' => 't',
        'Ŧ' => 'T',
        'ƀ' => 'b',
        'ɨ' => 'i',
        _ => return None,
    })
}

/// Latin ligatures and letters the root collation expands.
fn expansion(c: char) -> Option<&'static str> {
    Some(match c {
        'æ' => "ae",
        'Æ' => "AE",
        'œ' => "oe",
        'Œ' => "OE",
        'ß' => "ss",
        'ẞ' => "SS",
        _ => return None,
    })
}

#[derive(Default)]
struct SortKey {
    primary: Vec<u32>,
    secondary: Vec<u32>,
    tertiary: Vec<u32>,
}

fn mark_weight(cp: u32) -> u32 {
    for (i, group) in MARK_ORDER.iter().enumerate() {
        if group.contains(&cp) {
            return 2 + i as u32;
        }
    }
    0x1000 + cp
}

/// Primary weights: each symbol-table entry has a region of its own; digits, Latin letters, other letters, and
/// everything else follow in regions after the table.
const REGION: u32 = 1 << 24;

fn table_end() -> u32 {
    VARIABLE_ORDER.last().map_or(0, |(_, w, _)| *w) + 1
}

/// Cyrillic letters with a primary weight of their own right after another (`і` and `й` after `и`, ...).
fn cyrillic_extra(c: char) -> Option<(char, u32)> {
    Some(match c {
        'ә' => ('а', 1),
        'ғ' => ('г', 1),
        'ђ' => ('д', 1),
        'є' => ('е', 1),
        'ѕ' => ('з', 1),
        'і' => ('и', 1),
        'й' => ('и', 2),
        'ј' => ('и', 3),
        'қ' => ('к', 1),
        'љ' => ('л', 1),
        'ң' => ('н', 1),
        'њ' => ('н', 2),
        'ө' => ('о', 1),
        'ћ' => ('т', 1),
        'ү' => ('у', 1),
        'ұ' => ('у', 2),
        'һ' => ('х', 1),
        'џ' => ('ч', 1),
        _ => return None,
    })
}

fn primary_weight(c: char) -> u32 {
    let cp = c as u32;
    let end = table_end();
    if let Some(w) = variable_weight(cp) {
        return w * REGION;
    }
    if let Some(d) = digit_value(cp) {
        return end * REGION + d;
    }
    let letters = (end + 2) * REGION;
    if is_katakana(cp) {
        return letters + (cp - 0x60) * 8;
    }
    let lower = c.to_lowercase().next().unwrap_or(c);
    if lower.is_ascii_lowercase() {
        return (end + 1) * REGION + (lower as u32 - 'a' as u32) * 4;
    }
    if let Some((base, step)) = latin_extra(lower) {
        return (end + 1) * REGION + (base as u32 - 'a' as u32) * 4 + step;
    }
    if let Some((base, step)) = cyrillic_extra(lower) {
        return letters + base as u32 * 8 + step;
    }
    if c.is_alphabetic() || c.is_numeric() {
        return letters + lower as u32 * 8;
    }
    if !c.is_alphanumeric() && is_assigned(c) {
        // Other symbols sort by code point among the table's symbols, before the CJK marks and currency signs.
        let check = variable_weight(0x2713).unwrap_or(0);
        return check * REGION + 1 + cp;
    }
    (end + 3) * REGION + cp
}

fn is_assigned(c: char) -> bool {
    unicode_normalization::char::is_public_assigned(c)
}

fn push_base(key: &mut SortKey, c: char, compat: bool) {
    key.primary.push(primary_weight(c));
    key.secondary.push(0);
    let upper = c.is_uppercase() || (c.to_lowercase().next() != Some(c) && !c.is_lowercase());
    let variant = compat || is_katakana(c as u32);
    key.tertiary
        .push(u32::from(upper) + if variant { 2 } else { 0 });
}

fn push_char(key: &mut SortKey, c: char) {
    let cp = c as u32;
    if is_ignorable(cp) {
        return;
    }
    if let Some((w, t)) = variable_entry(cp) {
        key.primary.push(w * REGION);
        key.secondary.push(0);
        key.tertiary.push(t * 4);
        return;
    }
    if let Some(text) = expansion(c) {
        for e in text.chars() {
            push_base(key, e, true);
        }
        return;
    }
    if let Some(base) = stroked(c) {
        push_base(key, base, false);
        key.secondary.push(mark_weight(0x338));
        key.tertiary.push(0);
        return;
    }
    if let Some(base) = match c {
        'ð' => Some('d'),
        'Ð' => Some('D'),
        'ґ' => Some('г'),
        'Ґ' => Some('Г'),
        _ => None,
    } {
        // A variant of the base letter after its other accented forms.
        push_base(key, base, false);
        key.secondary.push(0xFFF);
        key.tertiary.push(0);
        return;
    }
    if cyrillic_extra(c.to_lowercase().next().unwrap_or(c)).is_some() {
        push_base(key, c, false);
        return;
    }
    let mut canonical = Vec::new();
    unicode_normalization::char::decompose_canonical(c, |d| canonical.push(d));
    let mut compatible = Vec::new();
    unicode_normalization::char::decompose_compatible(c, |d| compatible.push(d));
    let compat = canonical != compatible;
    for d in compatible {
        if unicode_normalization::char::is_combining_mark(d) {
            key.secondary.push(mark_weight(d as u32));
            key.tertiary.push(0);
        } else if d == c || latin_extra(d).is_some() || d.is_ascii() || !needs_split(d) {
            push_base(key, d, compat);
        } else {
            push_char(key, d);
        }
    }
}

/// Whether a decomposition result still needs its own decomposition (only for expansions and stroked letters).
fn needs_split(c: char) -> bool {
    expansion(c).is_some() || stroked(c).is_some()
}

fn sort_key(units: &[u16]) -> SortKey {
    // Canonically equivalent strings compare equal: decompose (and reorder marks) first.
    let mut key = SortKey::default();
    for run in runs(units) {
        match run {
            Run::Text(text) => {
                let chars: Vec<char> = text.nfd().collect();
                let mut i = 0;
                while i < chars.len() {
                    // `й` is a letter of its own, not `и` with a breve.
                    if matches!(chars[i], 'и' | 'И') && chars.get(i + 1) == Some(&'\u{306}') {
                        push_char(&mut key, if chars[i] == 'и' { 'й' } else { 'Й' });
                        i += 2;
                        continue;
                    }
                    push_char(&mut key, chars[i]);
                    i += 1;
                }
            }
            Run::Lone(u) => {
                key.primary.push((table_end() + 3) * REGION + u as u32);
                key.secondary.push(0);
                key.tertiary.push(0);
            }
        }
    }
    key
}

/// `localeCompare` without locale or options: an approximation of the ICU root collation JavaScriptCore uses
/// (tertiary strength, punctuation not ignored): whitespace and punctuation, then digits, then letters
/// alphabetically; accents break ties before case, and lowercase sorts before uppercase. Returns -1, 0, or 1.
pub fn locale_compare(a: &[u16], b: &[u16]) -> f64 {
    if a == b {
        return 0.0;
    }
    let (ka, kb) = (sort_key(a), sort_key(b));
    let order = ka
        .primary
        .cmp(&kb.primary)
        .then_with(|| ka.secondary.cmp(&kb.secondary))
        .then_with(|| ka.tertiary.cmp(&kb.tertiary));
    match order {
        std::cmp::Ordering::Less => -1.0,
        std::cmp::Ordering::Equal => 0.0,
        std::cmp::Ordering::Greater => 1.0,
    }
}
