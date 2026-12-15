//! Buffer write-side host methods (split from `host` for size): `write`,
//! `fill`, `copy`, and `compare`.

use super::super::args::{
    Arg, arg_at, integer_arg, invalid_type, number_text, out_of_range, received, to_number,
};
use super::super::codecs::{encode, hex_decode, utf8_chars};
use super::super::{Encoding, MAX_LENGTH, fail, unknown_encoding};
use super::{view, write_bytes};
use crate::interp::errors::{ErrorType, JsResult};
use crate::object::{BytesData, to_uint8};
use crate::value::Value;

/// `write(string, offset, length, encoding)`.
pub(super) fn write_string(buf: &BytesData, args: &[Arg]) -> JsResult<Value> {
    let len = buf.length as f64;
    // Bun reads an empty encoding as UTF-8 (`!encoding`), except one given in place of the offset.
    let mut strict = false;
    let (offset, length, encoding_arg) = match (arg_at(args, 1), arg_at(args, 2), arg_at(args, 3)) {
        (Arg::Undefined, _, _) => (0.0, len, Arg::Undefined),
        (Arg::String(e), Arg::Undefined, _) => {
            strict = true;
            (0.0, len, Arg::String(e))
        }
        (offset, length, encoding) => {
            let offset = integer_arg(&offset, "offset", 0.0, len)?;
            let remaining = len - offset;
            match length {
                Arg::Undefined => (offset, remaining, encoding),
                Arg::String(e) => (offset, remaining, Arg::String(e)),
                length => (
                    offset,
                    integer_arg(&length, "length", 0.0, len)?.min(remaining),
                    encoding,
                ),
            }
        }
    };
    let string = match arg_at(args, 0) {
        Arg::String(s) => s,
        other => return Err(invalid_type("string", "of type string", &other)),
    };
    let enc = match &encoding_arg {
        Arg::Undefined => Encoding::Utf8,
        Arg::String(s) if s.units().is_empty() && !strict => Encoding::Utf8,
        Arg::String(s) => {
            Encoding::named(&s.to_rust()).ok_or_else(|| unknown_encoding(&s.to_rust()))?
        }
        other => return Err(unknown_encoding(&received(other))),
    };
    let room = length as usize;
    let bytes: Vec<u8> = match enc {
        Encoding::Utf8 => {
            let mut out = Vec::new();
            for c in utf8_chars(string.units()) {
                if out.len() + c.len() > room {
                    break;
                }
                out.extend(c);
            }
            out
        }
        Encoding::Utf16le => string
            .units()
            .iter()
            .take(room / 2)
            .flat_map(|u| u.to_le_bytes())
            .collect(),
        Encoding::Hex => hex_decode(string.units(), room),
        other => {
            let mut all = encode(string.units(), other);
            all.truncate(room);
            all
        }
    };
    write_bytes(buf, offset as usize, &bytes);
    Ok(Value::Number(bytes.len() as f64))
}

/// `fill(value, offset, end, encoding)` (`_fill` and the native fill).
pub(in super::super) fn fill(buf: &BytesData, args: &[Arg]) -> JsResult<()> {
    let len = buf.length;
    let mut value = arg_at(args, 0);
    let mut offset = arg_at(args, 1);
    let mut end = arg_at(args, 2);
    let mut enc = None;
    if let Arg::String(s) = &value {
        let mut encoding = arg_at(args, 3);
        if matches!(offset, Arg::Undefined | Arg::String(_)) {
            encoding = offset.clone();
            offset = Arg::Number(0.0);
            end = Arg::Number(len as f64);
        } else if let Arg::String(_) = end {
            encoding = end.clone();
            end = Arg::Number(len as f64);
        }
        let normalized = match &encoding {
            Arg::Undefined => Some(Encoding::Utf8),
            Arg::String(e) => Encoding::named(&e.to_rust()),
            _ => None,
        };
        let Some(normalized) = normalized else {
            if !matches!(encoding, Arg::String(_)) {
                return Err(invalid_type("encoding", "of type string", &encoding));
            }
            return Err(unknown_encoding(received(&encoding).trim_matches('\'')));
        };
        let units = s.units();
        if units.is_empty() {
            value = Arg::Number(0.0);
        } else if units.len() == 1
            && ((normalized == Encoding::Utf8 && units[0] < 128) || normalized == Encoding::Latin1)
        {
            value = Arg::Number(units[0] as f64);
        }
        enc = Some(normalized);
    }
    let (start, stop) = match offset {
        Arg::Undefined => (0, len),
        offset => {
            let start = integer_arg(&offset, "offset", 0.0, MAX_LENGTH)? as usize;
            let stop = match end {
                Arg::Undefined => len,
                end => integer_arg(&end, "end", 0.0, len as f64)? as usize,
            };
            if start >= stop {
                return Ok(());
            }
            (start, stop)
        }
    };
    let span = stop - start;
    let pattern: Vec<u8> = match &value {
        Arg::Number(n) => {
            let byte = to_uint8(*n);
            write_bytes(buf, start, &vec![byte; span]);
            return Ok(());
        }
        Arg::String(s) => match enc.unwrap_or(Encoding::Utf8) {
            Encoding::Hex => hex_decode(s.units(), span),
            other => encode(s.units(), other),
        },
        Arg::Bytes(b) => view(b),
        other => {
            let byte = (to_number(other)? as i64 & 255) as u8;
            write_bytes(buf, start, &vec![byte; span]);
            return Ok(());
        }
    };
    if pattern.is_empty() {
        if let Arg::Bytes(_) = value {
            return Err(fail(
                ErrorType::TypeError,
                "Buffer cannot be empty",
                Some("ERR_INVALID_ARG_VALUE"),
            ));
        }
        let shown = match &value {
            Arg::String(s) => format!("'{}'", s.to_rust()),
            Arg::Bytes(_) => "<Buffer >".into(),
            other => received(other),
        };
        return Err(fail(
            ErrorType::TypeError,
            format!("The argument 'value' is invalid. Received {shown}"),
            Some("ERR_INVALID_ARG_VALUE"),
        ));
    }
    let filled: Vec<u8> = pattern.iter().copied().cycle().take(span).collect();
    write_bytes(buf, start, &filled);
    Ok(())
}

/// `copy(target, targetStart, sourceStart, sourceEnd)`.
pub(super) fn copy(buf: &BytesData, args: &[Arg]) -> JsResult<Value> {
    let target = match arg_at(args, 0) {
        Arg::Bytes(t) => t,
        other => {
            return Err(invalid_type(
                "target",
                "an instance of Buffer or Uint8Array",
                &other,
            ));
        }
    };
    let integer = |value: &Arg| -> JsResult<f64> {
        let n = to_number(value)?;
        Ok(if n.fract() == 0.0 {
            n
        } else if !n.is_nan() && n.abs() <= 9_007_199_254_740_991.0 {
            n.floor()
        } else {
            0.0
        })
    };
    let source_len = buf.length as f64;
    let target_start = match arg_at(args, 1) {
        Arg::Undefined => 0.0,
        v => {
            let n = integer(&v)?;
            if n < 0.0 {
                return Err(out_of_range("targetStart", ">= 0", &Arg::Number(n)));
            }
            n
        }
    };
    let source_start = match arg_at(args, 2) {
        Arg::Undefined => 0.0,
        v => {
            let n = integer(&v)?;
            if n < 0.0 || n > source_len {
                return Err(out_of_range(
                    "sourceStart",
                    &format!(">= 0 && <= {}", number_text(source_len)),
                    &Arg::Number(n),
                ));
            }
            n
        }
    };
    let mut source_end = match arg_at(args, 3) {
        Arg::Undefined => source_len,
        v => {
            let n = integer(&v)?;
            if n < 0.0 {
                return Err(out_of_range("sourceEnd", ">= 0", &Arg::Number(n)));
            }
            n
        }
    };
    let target_len = target.length as f64;
    if target_start >= target_len || source_start >= source_end {
        return Ok(Value::Number(0.0));
    }
    if source_end - source_start > target_len - target_start {
        source_end = source_start + target_len - target_start;
    }
    let mut count = source_end - source_start;
    if count > source_len - source_start {
        count = source_len - source_start;
    }
    if count <= 0.0 {
        return Ok(Value::Number(0.0));
    }
    let bytes = view(buf);
    let from = source_start as usize;
    write_bytes(
        &target,
        target_start as usize,
        &bytes[from..from + count as usize],
    );
    Ok(Value::Number(count))
}

/// `compare(target, targetStart, targetEnd, sourceStart, sourceEnd)`, as Bun checks its offsets.
pub(super) fn compare(buf: &BytesData, args: &[Arg]) -> JsResult<Value> {
    let target = match arg_at(args, 0) {
        Arg::Bytes(t) => t,
        other => {
            return Err(invalid_type(
                "target",
                "an instance of Buffer or Uint8Array",
                &other,
            ));
        }
    };
    let source = view(buf);
    let other = view(&target);
    let start_arg = |i: usize, name: &str| -> JsResult<f64> {
        match arg_at(args, i) {
            Arg::Undefined => Ok(0.0),
            v => integer_arg(&v, name, 0.0, MAX_LENGTH),
        }
    };
    let end_arg = |i: usize, name: &str, len: usize| -> JsResult<f64> {
        match arg_at(args, i) {
            Arg::Undefined => Ok(len as f64),
            v => {
                let n = integer_arg(&v, name, 0.0, MAX_LENGTH)?;
                if n > len as f64 {
                    return Err(out_of_range(name, &format!(">= 0 and <= {len}"), &v));
                }
                Ok(n)
            }
        }
    };
    let target_start = start_arg(1, "targetStart")?;
    let target_end = end_arg(2, "targetEnd", other.len())?;
    let source_start = start_arg(3, "sourceStart")?;
    let source_end = end_arg(4, "sourceEnd", source.len())?;
    if source_start >= source_end {
        return Ok(Value::Number(if target_start >= target_end {
            0.0
        } else {
            -1.0
        }));
    }
    if target_start >= target_end {
        return Ok(Value::Number(1.0));
    }
    let a = &source[(source_start as usize).min(source.len())..source_end as usize];
    let b = &other[(target_start as usize).min(other.len())..target_end as usize];
    Ok(Value::Number(match a.cmp(b) {
        std::cmp::Ordering::Less => -1.0,
        std::cmp::Ordering::Equal => 0.0,
        std::cmp::Ordering::Greater => 1.0,
    }))
}
