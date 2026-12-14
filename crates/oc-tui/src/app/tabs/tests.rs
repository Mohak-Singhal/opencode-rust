//! Unit tests.

use super::*;

#[test]
fn tabs_fit() {
    let (start, w) = tab_layout(3, 0, 100);
    assert_eq!(start, 0);
    assert_eq!(w.iter().sum::<usize>(), 96);
    let (start, w) = tab_layout(20, 19, 80);
    assert!(start > 0);
    assert!(w.iter().all(|x| *x >= 8));
}

#[test]
fn detail_and_clamp() {
    assert_eq!(
        session_tab_detail("proj", Some("feat"), Some("main"), true),
        "proj ⎇ feat"
    );
    assert_eq!(
        session_tab_detail("proj", Some("main"), Some("main"), true),
        "proj"
    );
    assert_eq!(
        session_tab_detail("proj", Some("feat"), Some("main"), false),
        "proj"
    );
    assert_eq!(clamp_rail(42, 200), 42);
    assert_eq!(clamp_rail(100, 200), 72);
    assert_eq!(clamp_rail(42, 60), 16);
    assert_eq!(clamp_rail(1, 200), 5);
}
