//! Unit tests.

use super::jobs::session_family;
use super::*;

#[test]
fn family_prefixes() {
    let s = vec![
        ("root".to_string(), None),
        ("a".to_string(), Some("root".to_string())),
        ("a1".to_string(), Some("a".to_string())),
        ("b".to_string(), Some("root".to_string())),
    ];
    let f = session_family(&s, "a1");
    assert_eq!(
        f,
        vec![
            ("a".into(), "".into()),
            ("a1".into(), "└─ ".into()),
            ("b".into(), "".into())
        ]
    );
}

/// A parent cycle in server data (or a session that is its own parent) used to recurse until
/// the stack overflowed, which aborts the process.
#[test]
fn family_parent_cycle_terminates() {
    let s = vec![
        ("a".to_string(), Some("b".to_string())),
        ("b".to_string(), Some("a".to_string())),
    ];
    assert_eq!(
        session_family(&s, "a"),
        vec![("b".to_string(), "".to_string())]
    );
    let s = vec![
        ("a".to_string(), Some("a".to_string())),
        ("c".to_string(), Some("a".to_string())),
    ];
    assert_eq!(
        session_family(&s, "a"),
        vec![("c".to_string(), "".to_string())]
    );
}
