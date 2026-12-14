//! Node's `Buffer` (2.3.1, #64365). Port of `stdlib/buffer.ts`.
//!
//! Upstream builds the global on the host's (Bun's) `Buffer`: a Buffer is a Uint8Array (a [`BytesData`] view marked
//! `node`) whose prototype is `Buffer.prototype`, itself inheriting from `Uint8Array.prototype`. Its own statics,
//! `toString`, `toJSON`, `slice`/`subarray` (views on the same memory) and `equals` are upstream's code; `compare`,
//! `indexOf`/`lastIndexOf`/`includes`, `write`, `fill`, `copy`, the `read*`/`write*` number methods and the swaps are
//! handed to the host Buffer as they are, so they follow Node's `lib/buffer.js` as Bun implements it, with its argument
//! checks and error texts (each error carries Node's `code`). Arguments reach those host methods as upstream passes
//! them: a Uint8Array as a Buffer over the same memory, a primitive as it is, any other object as a number.

use std::rc::Rc;

use crate::interp::coerce::{coerce_to_number, coerce_to_string};
use crate::interp::errors::{ErrorType, JsResult, Thrown, type_error};
use crate::interp::function::{
    Method, NResult, NativeFn, arg, constructor, method, methods, prototype_from, receiver,
};
use crate::interp::globals::create_error_value;
use crate::interp::{Rt, describe_value};
use crate::number;
use crate::object::{
    BytesData, HIDDEN, Obj, ObjKind, define, define_data, get_str, record, to_uint8,
};
use crate::stdlib::bytes::encode_base64;
use crate::value::{JsStr, Value};

mod args;
mod codecs;
mod global;
mod host;

use args::{
    Arg, arg_at, argument, bounds_error, check_bounds, index, integer_arg, invalid_type,
    number_arg, number_text, offset_or_zero, out_of_range, received, specific_type, to_number,
};
use codecs::{byte_length, hex_decode, utf8_chars};
pub use codecs::{decode, encode, inspect};
pub use global::{buffer_global, buffer_value, to_text, utf8_text};
use host::{NUMERIC, Out, fill, host_method, write_bytes};

/// Bun's `kMaxLength`, the bound Node's offset checks name.
const MAX_LENGTH: f64 = 4_294_967_296.0;

/// A text encoding a Buffer converts strings with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Encoding {
    Utf8,
    Hex,
    Base64,
    Base64Url,
    Latin1,
    Ascii,
    Utf16le,
}

impl Encoding {
    /// The encoding a name stands for, ignoring case (upstream's list of names).
    pub fn named(name: &str) -> Option<Encoding> {
        Some(match name.to_ascii_lowercase().as_str() {
            "utf8" | "utf-8" => Encoding::Utf8,
            "hex" => Encoding::Hex,
            "base64" => Encoding::Base64,
            "base64url" => Encoding::Base64Url,
            "latin1" | "binary" => Encoding::Latin1,
            "ascii" => Encoding::Ascii,
            "ucs2" | "ucs-2" | "utf16le" | "utf-16le" => Encoding::Utf16le,
            _ => return None,
        })
    }
}

/// A program error of `t` carrying Node's `code`, thrown.
fn fail(t: ErrorType, message: impl AsRef<str>, code: Option<&str>) -> Thrown {
    let rt = crate::interp::rt();
    let value = create_error_value(rt.builtins.error(t), Some(message.as_ref()));
    if let Some(code) = code {
        define_data(&value, "code", Value::str(code));
    }
    Thrown::Value(Value::Object(value))
}

fn unknown_encoding(name: &str) -> Thrown {
    fail(
        ErrorType::TypeError,
        format!("Unknown encoding: {name}"),
        Some("ERR_UNKNOWN_ENCODING"),
    )
}

/// The encoding an argument names; `None` when it is `undefined`.
fn encoding(value: &Value) -> JsResult<Option<Encoding>> {
    match value {
        Value::Undefined => Ok(None),
        Value::String(s) => Encoding::named(&s.to_rust())
            .map(Some)
            .ok_or_else(|| unknown_encoding(&s.to_rust())),
        other => Err(unknown_encoding(&coerce_to_string(other).to_rust())),
    }
}

fn is_encoding(value: &Value) -> bool {
    matches!(value, Value::String(s) if Encoding::named(&s.to_rust()).is_some())
}
