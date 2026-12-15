//! `Uint8Array` element methods (split from `bytes` for size): from/at/
//! slice/subarray/set/fill/copyWithin/with/sort and base64 views.

use crate::interp::callback::apply_collection_callback;
use crate::interp::coerce::{coerce_to_integer, coerce_to_number};
use crate::interp::errors::range_error;
use crate::interp::function::{NResult, arg};
use crate::interp::{Rt, Site};
use crate::object::{BytesData, Obj, ObjKind, get, to_uint8};
use crate::value::{PropKey, Value};

use super::codecs::{Base64Alphabet, base64_options, encode_base64_options, option_text};
use super::{
    bytes_obj, bytes_receiver, collect_bytes, opt_number, relative, search_value, sorted_bytes,
    view_of,
};

pub(super) fn bytes_from(rt: &Rt, site: Site, _this: Value, args: Vec<Value>) -> NResult {
    let mapper = match arg(&args, 1) {
        Value::Undefined => None,
        mapper => match apply_collection_callback(&mapper, "Uint8Array.from") {
            Ok(apply) => Some((apply, arg(&args, 2))),
            Err(e) => return NResult::err(e),
        },
    };
    let rt = rt.clone();
    NResult::future(async move {
        let bytes =
            collect_bytes(&rt, &arg(&args, 0), "Uint8Array.from", site, mapper, true).await?;
        Ok(Value::Object(bytes_obj(&rt.builtins.uint8_array, bytes)))
    })
}

pub(super) fn bytes_at(_rt: &Rt, _site: Site, this: Value, args: Vec<Value>) -> NResult {
    NResult::from(bytes_receiver(&this, "at").map(|o| {
        let view = view_of(&o);
        let n = opt_number(&arg(&args, 0)).unwrap_or(0.0);
        let k = if n >= 0.0 { n } else { view.length as f64 + n };
        if k < 0.0 || k >= view.length as f64 {
            Value::Undefined
        } else {
            view.get(k as usize)
                .map(|b| Value::Number(b as f64))
                .unwrap_or_default()
        }
    }))
}

pub(super) fn bytes_slice(rt: &Rt, _site: Site, this: Value, args: Vec<Value>) -> NResult {
    NResult::from(bytes_receiver(&this, "slice").map(|o| {
        let view = view_of(&o);
        let start = relative(opt_number(&arg(&args, 0)), view.length, 0);
        let end = relative(opt_number(&arg(&args, 1)), view.length, view.length);
        let bytes = view.to_vec();
        let slice = if start < end {
            bytes[start..end].to_vec()
        } else {
            Vec::new()
        };
        Value::Object(bytes_obj(&rt.builtins.uint8_array, slice))
    }))
}

pub(super) fn bytes_subarray(rt: &Rt, _site: Site, this: Value, args: Vec<Value>) -> NResult {
    NResult::from(bytes_receiver(&this, "subarray").map(|o| {
        let view = view_of(&o);
        let start = relative(opt_number(&arg(&args, 0)), view.length, 0);
        let end = relative(opt_number(&arg(&args, 1)), view.length, view.length);
        let sub = BytesData {
            buffer: view.buffer.clone(),
            offset: view.offset + start,
            length: end.saturating_sub(start),
            node: false,
        };
        Value::Object(Obj::new(
            Some(rt.builtins.uint8_array.clone()),
            ObjKind::Bytes(sub),
        ))
    }))
}

pub(super) fn bytes_set(rt: &Rt, site: Site, this: Value, args: Vec<Value>) -> NResult {
    let target = match bytes_receiver(&this, "set") {
        Ok(t) => t,
        Err(e) => return NResult::err(e),
    };
    let offset = opt_number(&arg(&args, 1)).unwrap_or(0.0);
    let rt = rt.clone();
    NResult::future(async move {
        let source =
            collect_bytes(&rt, &arg(&args, 0), "Uint8Array.set", site, None, false).await?;
        let view = view_of(&target);
        if !(offset.is_finite() && offset >= 0.0)
            || source.len() as f64 + offset > view.length as f64
        {
            return Err(range_error(
                "Uint8Array.set: the source does not fit at that offset.",
            ));
        }
        for (i, b) in source.iter().enumerate() {
            view.set(offset as usize + i, *b);
        }
        Ok(Value::Undefined)
    })
}

pub(super) fn bytes_fill(_rt: &Rt, _site: Site, this: Value, args: Vec<Value>) -> NResult {
    NResult::from(bytes_receiver(&this, "fill").map(|o| {
        let view = view_of(&o);
        let value = to_uint8(coerce_to_number(&arg(&args, 0)));
        let start = relative(opt_number(&arg(&args, 1)), view.length, 0);
        let end = relative(opt_number(&arg(&args, 2)), view.length, view.length);
        for i in start..end.max(start) {
            view.set(i, value);
        }
        Value::Object(o)
    }))
}

pub(super) fn bytes_copy_within(_rt: &Rt, _site: Site, this: Value, args: Vec<Value>) -> NResult {
    NResult::from(bytes_receiver(&this, "copyWithin").map(|o| {
        let view = view_of(&o);
        let len = view.length;
        let to = relative(opt_number(&arg(&args, 0)), len, 0);
        let from = relative(opt_number(&arg(&args, 1)), len, 0);
        let final_ = relative(opt_number(&arg(&args, 2)), len, len);
        let count = final_.saturating_sub(from).min(len.saturating_sub(to));
        if count > 0 {
            let bytes = view.to_vec();
            for i in 0..count {
                view.set(to + i, bytes[from + i]);
            }
        }
        Value::Object(o)
    }))
}

pub(super) fn bytes_with(rt: &Rt, _site: Site, this: Value, args: Vec<Value>) -> NResult {
    NResult::from(bytes_receiver(&this, "with").and_then(|o| {
        let mut bytes = view_of(&o).to_vec();
        let index = opt_number(&arg(&args, 0)).unwrap_or(0.0);
        let len = bytes.len() as f64;
        let resolved = if index < 0.0 { len + index } else { index };
        if resolved < 0.0 || resolved >= len {
            return Err(range_error("Uint8Array.with index is out of range."));
        }
        bytes[resolved as usize] = to_uint8(coerce_to_number(&arg(&args, 1)));
        Ok(Value::Object(bytes_obj(&rt.builtins.uint8_array, bytes)))
    }))
}

pub(super) fn bytes_sort(rt: &Rt, site: Site, this: Value, args: Vec<Value>) -> NResult {
    let target = match bytes_receiver(&this, "sort") {
        Ok(t) => t,
        Err(e) => return NResult::err(e),
    };
    let comparator = arg(&args, 0);
    if comparator.is_undefined() {
        let view = view_of(&target);
        let mut bytes = view.to_vec();
        bytes.sort_unstable();
        for (i, b) in bytes.into_iter().enumerate() {
            view.set(i, b);
        }
        return NResult::ok(Value::Object(target));
    }
    let rt = rt.clone();
    NResult::future(async move {
        let sorted = sorted_bytes(&rt, &target, &comparator, "Uint8Array.sort", site).await?;
        let view = view_of(&target);
        for (i, b) in sorted.into_iter().enumerate() {
            view.set(i, b);
        }
        Ok(Value::Object(target))
    })
}

pub(super) fn bytes_to_sorted(rt: &Rt, site: Site, this: Value, args: Vec<Value>) -> NResult {
    let target = match bytes_receiver(&this, "toSorted") {
        Ok(t) => t,
        Err(e) => return NResult::err(e),
    };
    let comparator = arg(&args, 0);
    if comparator.is_undefined() {
        let mut bytes = view_of(&target).to_vec();
        bytes.sort_unstable();
        return NResult::ok(Value::Object(bytes_obj(&rt.builtins.uint8_array, bytes)));
    }
    let rt = rt.clone();
    NResult::future(async move {
        let sorted = sorted_bytes(&rt, &target, &comparator, "Uint8Array.toSorted", site).await?;
        Ok(Value::Object(bytes_obj(&rt.builtins.uint8_array, sorted)))
    })
}

pub(super) fn bytes_last_index_of(_rt: &Rt, _site: Site, this: Value, args: Vec<Value>) -> NResult {
    NResult::from(bytes_receiver(&this, "lastIndexOf").map(|o| {
        let bytes = view_of(&o).to_vec();
        let search = search_value(&arg(&args, 0));
        let len = bytes.len() as f64;
        if bytes.is_empty() {
            return Value::Number(-1.0);
        }
        let n = if args.len() < 2 {
            len - 1.0
        } else {
            coerce_to_integer(&arg(&args, 1))
        };
        if n == f64::NEG_INFINITY {
            return Value::Number(-1.0);
        }
        let mut k = if n >= 0.0 { n.min(len - 1.0) } else { len + n };
        while k >= 0.0 {
            if bytes[k as usize] as f64 == search {
                return Value::Number(k);
            }
            k -= 1.0;
        }
        Value::Number(-1.0)
    }))
}

pub(super) fn bytes_to_base64(_rt: &Rt, _site: Site, this: Value, args: Vec<Value>) -> NResult {
    let made = bytes_receiver(&this, "toBase64").and_then(|o| {
        let options = base64_options(&arg(&args, 0), "Uint8Array.prototype.toBase64")?;
        let alphabet = match option_text(
            options.as_ref(),
            "alphabet",
            &["base64", "base64url"],
            "Uint8Array.prototype.toBase64",
        )? {
            "base64" => Base64Alphabet::Standard,
            _ => Base64Alphabet::Url,
        };
        let omit_padding = options
            .as_ref()
            .map(|options| get(options, &PropKey::str("omitPadding")))
            .transpose()?
            .is_some_and(|value| value.truthy());
        Ok(Value::from(encode_base64_options(
            &view_of(&o).to_vec(),
            alphabet,
            omit_padding,
        )))
    });
    NResult::from(made)
}
