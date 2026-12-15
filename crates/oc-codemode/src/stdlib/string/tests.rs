use super::search::last_index_of;
use super::units::{index_of, pad};
use super::*;

fn u(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

#[test]
fn collation_orders_like_icu_root() {
    let mut words = vec![
        "résumé", "resume", "Resume", "résume", "a b", "ab", "a-b", "a_b", "a.b", "10", "9", "1",
    ];
    words.sort_by(|a, b| locale_compare(&u(a), &u(b)).partial_cmp(&0.0).unwrap());
    assert_eq!(
        words,
        [
            "1", "10", "9", "a b", "a_b", "a-b", "a.b", "ab", "resume", "Resume", "résume",
            "résumé"
        ]
    );
    let mut letters = vec![
        "a", "B", "b", "A", "é", "e", "f", "_", "1", " ", "Z", "z", "ä",
    ];
    letters.sort_by(|a, b| locale_compare(&u(a), &u(b)).partial_cmp(&0.0).unwrap());
    assert_eq!(
        letters,
        [
            " ", "_", "1", "a", "A", "ä", "b", "B", "e", "é", "f", "z", "Z"
        ]
    );
}

#[test]
fn split_and_search_helpers() {
    assert_eq!(index_of(&u("abcabc"), &u("c"), 3), Some(5));
    assert_eq!(last_index_of(&u("abcabc"), &u("b"), None), 4.0);
    assert_eq!(last_index_of(&u("abcabc"), &u("b"), Some(3.0)), 1.0);
    assert_eq!(pad(&u("a"), 4.0, None, true), u("   a"));
    assert_eq!(
        pad(&u("a"), 6.0, Some(&JsStr::from("xy")), false),
        u("axyxyx")
    );
}
