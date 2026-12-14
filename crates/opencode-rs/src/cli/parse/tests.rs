//! Unit tests for the lexer and parser.

use super::prim::{PVal, parse_prim};
use super::*;
use crate::cli::spec::IntCheck;

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

#[test]
fn lexes_like_effect() {
    let (t, rest) = lex(&s(&[
        "run", "-abc", "--x=1", "-5", "-c=false", "-", "--", "--y",
    ]));
    assert_eq!(rest, s(&["--y"]));
    assert_eq!(t.len(), 8);
    assert_eq!(
        t[4],
        Tok::Long {
            name: "x".into(),
            raw: "--x=1".into(),
            value: Some("1".into())
        }
    );
    assert_eq!(t[5], Tok::Value("-5".into()));
    assert_eq!(
        t[6],
        Tok::Short {
            flag: "c".into(),
            raw: "-c".into(),
            value: Some("false".into())
        }
    );
    assert_eq!(t[7], Tok::Value("-".into()));
}

#[test]
fn lexes_like_effect_4_0_6() {
    let (t, _) = lex(&s(&["--=x", "-abc=v", "-=1"]));
    assert_eq!(t[0], Tok::Value("--=x".into()));
    assert_eq!(
        t[1],
        Tok::Short {
            flag: "a".into(),
            raw: "-a".into(),
            value: None
        }
    );
    assert_eq!(
        t[2],
        Tok::Short {
            flag: "b".into(),
            raw: "-b".into(),
            value: None
        }
    );
    assert_eq!(
        t[3],
        Tok::Short {
            flag: "c".into(),
            raw: "-c".into(),
            value: Some("v".into())
        }
    );
    assert_eq!(
        t[4],
        Tok::Short {
            flag: "".into(),
            raw: "-".into(),
            value: Some("1".into())
        }
    );
}

#[test]
fn ints() {
    for (v, ok) in [
        ("1e3", true),
        ("+5", true),
        ("5.", false),
        (".5", false),
        (" 5", false),
        ("9007199254740992", false),
    ] {
        assert_eq!(parse_prim(Prim::Int(IntCheck::None), v).is_ok(), ok, "{v}");
    }
    assert_eq!(
        parse_prim(Prim::Int(IntCheck::None), ".5").unwrap_err(),
        "Expected an integer"
    );
    assert_eq!(
        parse_prim(Prim::Int(IntCheck::None), "1e3").unwrap(),
        PVal::Int(1000)
    );
}

#[test]
fn suggestions() {
    let c = s(&["format", "no-format", "c"]);
    assert_eq!(suggest("formt", &c), s(&["format"]));
    assert!(suggest("zzzzzz", &c).is_empty());
}
