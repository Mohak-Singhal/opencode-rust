//! `RegExp.escape` and the `RegExp` global with its prototype accessors and methods.

use std::rc::Rc;

use super::RegExpData;
use super::compile::{construct_regexp, regexp_data};
use super::matching::{exec_raw, match_to_value};
use crate::interp::Rt;
use crate::interp::coerce::coerce_to_string;
use crate::interp::errors::{JsResult, type_error};
use crate::interp::function::{
    NResult, NativeFn, arg, constructor, method, methods, prototype_from, receiver,
};
use crate::object::{Obj, ObjKind, define_accessor};
use crate::value::{JsStr, Value};

fn is_escape_whitespace(c: u32) -> bool {
    matches!(
        c,
        0x09 | 0x0A | 0x0B | 0x0C | 0x0D | 0x20 | 0xA0 | 0x1680 | 0x2000
            ..=0x200A | 0x2028 | 0x2029 | 0x202F | 0x205F | 0x3000 | 0xFEFF
    )
}

/// `RegExp.escape(string)` (EncodeForRegExpEscape per code point).
pub fn regexp_escape(s: &JsStr) -> JsStr {
    let units = s.units();
    let mut out: Vec<u16> = Vec::with_capacity(units.len() * 2);
    let mut i = 0;
    let push_hex = |out: &mut Vec<u16>, text: String| out.extend(text.encode_utf16());
    while i < units.len() {
        let c = units[i];
        let (cp, width) = if (0xD800..0xDC00).contains(&c)
            && i + 1 < units.len()
            && (0xDC00..0xE000).contains(&units[i + 1])
        {
            (
                0x10000 + (((c as u32) - 0xD800) << 10) + ((units[i + 1] as u32) - 0xDC00),
                2,
            )
        } else {
            (c as u32, 1)
        };
        if i == 0 && char::from_u32(cp).is_some_and(|ch| ch.is_ascii_alphanumeric()) {
            push_hex(&mut out, format!("\\x{cp:02x}"));
        } else if char::from_u32(cp).is_some_and(|ch| "^$\\.*+?()[]{}|/".contains(ch)) {
            out.push(b'\\' as u16);
            out.push(cp as u16);
        } else if let Some(letter) = match cp {
            0x09 => Some('t'),
            0x0A => Some('n'),
            0x0B => Some('v'),
            0x0C => Some('f'),
            0x0D => Some('r'),
            _ => None,
        } {
            out.push(b'\\' as u16);
            out.push(letter as u16);
        } else if char::from_u32(cp).is_some_and(|ch| ",-=<>#&!%:;@~'`\"".contains(ch))
            || is_escape_whitespace(cp)
            || (0xD800..0xE000).contains(&cp)
        {
            if cp <= 0xFF {
                push_hex(&mut out, format!("\\x{cp:02x}"));
            } else {
                push_hex(&mut out, format!("\\u{cp:04x}"));
            }
        } else {
            out.extend_from_slice(&units[i..i + width]);
        }
        i += width;
    }
    JsStr::from_units(out)
}

// ----- the RegExp global -----

const FLAG_PROPERTIES: [&str; 8] = [
    "hasIndices",
    "global",
    "ignoreCase",
    "multiline",
    "sticky",
    "unicode",
    "unicodeSets",
    "dotAll",
];

fn this_regexp(this: &Value, name: &str) -> JsResult<Obj> {
    receiver(this, &format!("RegExp.prototype.{name}"), |o| {
        matches!(o.kind(), ObjKind::RegExp(_))
    })
}

fn regexp_of(o: &Obj) -> &RegExpData {
    regexp_data(o).expect("RegExp receiver")
}

/// RegExp constructs identically with or without new, like JS.
pub fn regexp_global(rt: &Rt) -> Value {
    let b = &rt.builtins;
    let proto = b.regexp.clone();
    let ctor = constructor(
        &b.function,
        &proto,
        "RegExp",
        2,
        NativeFn {
            call: Rc::new(|rt, _, _, args| {
                // The call form preserves an existing RegExp when flags are omitted. The
                // construct form always creates a fresh instance, as required by `new`.
                if arg(&args, 1).is_undefined()
                    && let Value::Object(existing) = arg(&args, 0)
                    && regexp_data(&existing).is_some()
                {
                    return NResult::ok(Value::Object(existing));
                }
                NResult::Ready(construct_regexp(&args, &rt.builtins.regexp).map(Value::Object))
            }),
            construct: Some(Rc::new(|rt, _, args, new_target| {
                let proto = prototype_from(&new_target, &rt.builtins.regexp);
                NResult::Ready(construct_regexp(&args, &proto).map(Value::Object))
            })),
            callback: true,
        },
    );
    methods(
        &b.function,
        &ctor,
        vec![method("escape", 1, |_, _, _, args| match arg(&args, 0) {
            Value::String(s) => NResult::ok(regexp_escape(&s)),
            _ => NResult::err(type_error("RegExp.escape expects a string.")),
        })],
    );

    let is_proto =
        |this: &Value, proto: &Obj| matches!(this, Value::Object(o) if Rc::ptr_eq(&o.0, &proto.0));
    define_accessor(
        &proto,
        "source",
        Some(Rc::new({
            let proto = proto.clone();
            move |this: &Value| {
                if is_proto(this, &proto) {
                    return Ok(Value::str("(?:)"));
                }
                Ok(Value::String(
                    regexp_of(&this_regexp(this, "source")?).source_js(),
                ))
            }
        })),
        None,
    );
    define_accessor(
        &proto,
        "flags",
        Some(Rc::new({
            let proto = proto.clone();
            move |this: &Value| {
                if is_proto(this, &proto) {
                    return Ok(Value::str(""));
                }
                Ok(Value::str(&regexp_of(&this_regexp(this, "flags")?).flags))
            }
        })),
        None,
    );
    // The RegExp holds the only lastIndex, so exec/test and the String methods share one counter.
    define_accessor(
        &proto,
        "lastIndex",
        Some(Rc::new(|this: &Value| {
            Ok(Value::Number(
                regexp_of(&this_regexp(this, "lastIndex")?).last_index(),
            ))
        })),
        Some(Rc::new(|this: &Value, value: Value| {
            let o = this_regexp(this, "lastIndex")?;
            let number = crate::stdlib::number::to_number(&value)?;
            regexp_of(&o).set_last_index(number);
            Ok(())
        })),
    );
    for name in FLAG_PROPERTIES {
        let proto_flag = proto.clone();
        define_accessor(
            &proto,
            name,
            Some(Rc::new(move |this: &Value| {
                if is_proto(this, &proto_flag) {
                    return Ok(Value::Undefined);
                }
                Ok(Value::Bool(
                    regexp_of(&this_regexp(this, name)?).flag_set().get(name),
                ))
            })),
            None,
        );
    }
    let run = |name: &'static str| {
        method(name, 1, move |rt, _, this, args| {
            let o = match this_regexp(&this, name) {
                Ok(o) => o,
                Err(e) => return NResult::err(e),
            };
            let rx = regexp_of(&o);
            let text = coerce_to_string(&arg(&args, 0));
            let matched = exec_raw(rx, text.units());
            if name == "test" {
                return NResult::ok(matched.is_some());
            }
            NResult::ok(match matched {
                Some(m) => Value::Object(match_to_value(rt, rx, &text, &m)),
                None => Value::Null,
            })
        })
    };
    methods(
        &b.function,
        &proto,
        vec![
            run("exec"),
            run("test"),
            method("toString", 0, {
                let proto = proto.clone();
                move |_, _, this, _| {
                    if is_proto(&this, &proto) {
                        return NResult::ok("/(?:)/");
                    }
                    match this_regexp(&this, "toString") {
                        Ok(o) => NResult::ok(regexp_of(&o).display_js()),
                        Err(e) => NResult::err(e),
                    }
                }
            }),
        ],
    );
    Value::Object(ctor)
}
