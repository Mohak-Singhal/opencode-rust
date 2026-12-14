//! The methods handed to the host Buffer: number reads and writes, swaps, search, `write`, `fill`, `copy`, and `compare`.

use super::args::{
    Arg, arg_at, bounds_error, check_bounds, index, integer_arg, invalid_type, number_arg,
    number_text, offset_or_zero, out_of_range, received, to_number,
};
use super::codecs::{encode, hex_decode, utf8_chars};
use super::{Encoding, MAX_LENGTH, fail, unknown_encoding};
use crate::interp::errors::{ErrorType, JsResult};
use crate::object::{BytesData, to_uint8};
use crate::value::Value;

/// What a host method gives back: the receiver itself, or a value.
pub(super) enum Out {
    This,
    Value(Value),
}

fn view(bytes: &BytesData) -> Vec<u8> {
    bytes.to_vec()
}

pub(super) fn write_bytes(target: &BytesData, at: usize, bytes: &[u8]) {
    for (i, b) in bytes.iter().enumerate() {
        target.set(at + i, *b);
    }
}

fn read_number(name: &str, buf: &BytesData, args: &[Arg]) -> JsResult<Value> {
    let bytes = view(buf);
    let len = bytes.len();
    let (size, little, signed, float) = match name.trim_start_matches("read") {
        "UInt8" | "Uint8" => (1, true, false, false),
        "Int8" => (1, true, true, false),
        "UInt16LE" | "Uint16LE" => (2, true, false, false),
        "UInt16BE" | "Uint16BE" => (2, false, false, false),
        "Int16LE" => (2, true, true, false),
        "Int16BE" => (2, false, true, false),
        "UInt32LE" | "Uint32LE" => (4, true, false, false),
        "UInt32BE" | "Uint32BE" => (4, false, false, false),
        "Int32LE" => (4, true, true, false),
        "Int32BE" => (4, false, true, false),
        "FloatLE" => (4, true, false, true),
        "FloatBE" => (4, false, false, true),
        "DoubleLE" => (8, true, false, true),
        "DoubleBE" => (8, false, false, true),
        _ => return read_variable(name, &bytes, args),
    };
    let offset = offset_or_zero(args.first());
    let n = number_arg(&offset, "offset")?;
    let start = match (index(n, len), index(n + size as f64 - 1.0, len)) {
        (Some(i), Some(_)) => i,
        _ => return Err(bounds_error(&offset, len as f64 - size as f64, None)),
    };
    let mut chunk = bytes[start..start + size].to_vec();
    if !little {
        chunk.reverse();
    }
    Ok(Value::Number(read_le(&chunk, signed, float)))
}

/// A little-endian integer or float.
fn read_le(chunk: &[u8], signed: bool, float: bool) -> f64 {
    if float {
        return if chunk.len() == 4 {
            f32::from_le_bytes(chunk.try_into().expect("chunk.len() == 4")) as f64
        } else {
            f64::from_le_bytes(
                chunk
                    .try_into()
                    .expect("chunk is 8 bytes in the float branch"),
            )
        };
    }
    let mut value: u64 = 0;
    for (i, b) in chunk.iter().enumerate() {
        value |= (*b as u64) << (8 * i);
    }
    let bits = chunk.len() * 8;
    if signed && value >> (bits - 1) & 1 == 1 {
        return value as f64 - 2f64.powi(bits as i32);
    }
    value as f64
}

/// `readUIntLE`/`readUIntBE`/`readIntLE`/`readIntBE(offset, byteLength)`.
fn read_variable(name: &str, bytes: &[u8], args: &[Arg]) -> JsResult<Value> {
    let (little, signed) = match name {
        "readUIntLE" | "readUintLE" => (true, false),
        "readUIntBE" | "readUintBE" => (false, false),
        "readIntLE" => (true, true),
        "readIntBE" => (false, true),
        _ => unreachable!("{name}"),
    };
    let offset = arg_at(args, 0);
    if matches!(offset, Arg::Undefined) {
        return Err(invalid_type("offset", "of type number", &offset));
    }
    let size = match arg_at(args, 1) {
        Arg::Number(n) if (1.0..=6.0).contains(&n) && n.fract() == 0.0 => n as usize,
        other => return Err(bounds_error(&other, 6.0, Some("byteLength"))),
    };
    let len = bytes.len();
    let n = number_arg(&offset, "offset")?;
    let start = match (index(n, len), index(n + size as f64 - 1.0, len)) {
        (Some(i), Some(_)) => i,
        _ => return Err(bounds_error(&offset, len as f64 - size as f64, None)),
    };
    let mut chunk = bytes[start..start + size].to_vec();
    if !little {
        chunk.reverse();
    }
    Ok(Value::Number(read_le(&chunk, signed, false)))
}

/// The range text of Bun's integer write checks.
fn int_range(min: f64, max: f64, size: usize) -> String {
    if size > 4 {
        let bits = size * 8;
        if min == 0.0 {
            return format!(">= 0 and < 2 ** {bits}");
        }
        return format!(">= -(2 ** {}) and < 2 ** {}", bits - 1, bits - 1);
    }
    format!(">= {} and <= {}", number_text(min), number_text(max))
}

fn write_number(name: &str, buf: &BytesData, args: &[Arg]) -> JsResult<Value> {
    let len = buf.length;
    let value = arg_at(args, 0);
    let (size, little, min, max, float) = match name.trim_start_matches("write") {
        "UInt8" | "Uint8" => (1, true, 0.0, 255.0, false),
        "Int8" => (1, true, -128.0, 127.0, false),
        "UInt16LE" | "Uint16LE" => (2, true, 0.0, 65535.0, false),
        "UInt16BE" | "Uint16BE" => (2, false, 0.0, 65535.0, false),
        "Int16LE" => (2, true, -32768.0, 32767.0, false),
        "Int16BE" => (2, false, -32768.0, 32767.0, false),
        "UInt32LE" | "Uint32LE" => (4, true, 0.0, 4294967295.0, false),
        "UInt32BE" | "Uint32BE" => (4, false, 0.0, 4294967295.0, false),
        "Int32LE" => (4, true, -2147483648.0, 2147483647.0, false),
        "Int32BE" => (4, false, -2147483648.0, 2147483647.0, false),
        "FloatLE" => (4, true, 0.0, 0.0, true),
        "FloatBE" => (4, false, 0.0, 0.0, true),
        "DoubleLE" => (8, true, 0.0, 0.0, true),
        "DoubleBE" => (8, false, 0.0, 0.0, true),
        _ => return write_variable(name, buf, args),
    };
    let v = to_number(&value)?;
    let offset = offset_or_zero(args.get(1));
    let start = if float {
        check_bounds(&offset, len, size - 1)?
    } else if size == 1 {
        let n = number_arg(&offset, "offset")?;
        if v > max || v < min {
            return Err(out_of_range(
                "value",
                &int_range(min, max, 1),
                &Arg::Number(v),
            ));
        }
        match index(n, len) {
            Some(i) => i,
            None => return Err(bounds_error(&offset, len as f64 - 1.0, None)),
        }
    } else {
        if v > max || v < min {
            return Err(out_of_range(
                "value",
                &int_range(min, max, size),
                &Arg::Number(v),
            ));
        }
        check_bounds(&offset, len, size - 1)?
    };
    let mut bytes = if float {
        if size == 4 {
            (v as f32).to_le_bytes().to_vec()
        } else {
            v.to_le_bytes().to_vec()
        }
    } else {
        let bits = to_bits(v);
        bits.to_le_bytes()[..size].to_vec()
    };
    if !little {
        bytes.reverse();
    }
    write_bytes(buf, start, &bytes);
    Ok(Value::Number((start + size) as f64))
}

/// A number's low 64 bits as JS integer conversion gives them (NaN and infinities are 0).
fn to_bits(v: f64) -> u64 {
    if !v.is_finite() {
        return 0;
    }
    let t = v.trunc();
    if t.abs() < 9_223_372_036_854_775_808.0 {
        return t as i64 as u64;
    }
    t.rem_euclid(18_446_744_073_709_551_616.0) as u64
}

/// `writeUIntLE`/`writeUIntBE`/`writeIntLE`/`writeIntBE(value, offset, byteLength)`.
fn write_variable(name: &str, buf: &BytesData, args: &[Arg]) -> JsResult<Value> {
    let (little, signed) = match name {
        "writeUIntLE" | "writeUintLE" => (true, false),
        "writeUIntBE" | "writeUintBE" => (false, false),
        "writeIntLE" => (true, true),
        "writeIntBE" => (false, true),
        _ => unreachable!("{name}"),
    };
    let size = match arg_at(args, 2) {
        Arg::Number(n) if (1.0..=6.0).contains(&n) && n.fract() == 0.0 => n as usize,
        other => return Err(bounds_error(&other, 6.0, Some("byteLength"))),
    };
    let (min, max) = match (signed, size) {
        (false, 6) => (0.0, 281_474_976_710_655.0),
        (false, 5) => (0.0, 1_099_511_627_775.0),
        (false, 4) => (0.0, 4_294_967_295.0),
        (false, 3) => (0.0, 16_777_215.0),
        (false, 2) => (0.0, 65_535.0),
        (false, _) => (0.0, 255.0),
        (true, 6) => (-140_737_488_355_328.0, 140_737_488_355_327.0),
        (true, 5) => (-549_755_813_888.0, 549_755_813_887.0),
        (true, 4) => (-2_147_483_648.0, 2_147_483_647.0),
        (true, 3) => (-8_388_608.0, 8_388_607.0),
        (true, 2) => (-32_768.0, 32_767.0),
        (true, _) => (-128.0, 127.0),
    };
    let v = to_number(&arg_at(args, 0))?;
    let offset = arg_at(args, 1);
    let len = buf.length;
    let start = if size == 1 {
        let n = number_arg(&offset, "offset")?;
        if v > max || v < min {
            return Err(out_of_range(
                "value",
                &int_range(min, max, 1),
                &Arg::Number(v),
            ));
        }
        match index(n, len) {
            Some(i) => i,
            None => return Err(bounds_error(&offset, len as f64 - 1.0, None)),
        }
    } else {
        if v > max || v < min {
            return Err(out_of_range(
                "value",
                &int_range(min, max, size),
                &Arg::Number(v),
            ));
        }
        check_bounds(&offset, len, size - 1)?
    };
    let mut bytes = to_bits(v).to_le_bytes()[..size].to_vec();
    if !little {
        bytes.reverse();
    }
    write_bytes(buf, start, &bytes);
    Ok(Value::Number((start + size) as f64))
}

fn swap(buf: &BytesData, width: usize) -> JsResult<()> {
    if !buf.length.is_multiple_of(width) {
        return Err(fail(
            ErrorType::RangeError,
            format!("Buffer size must be a multiple of {}-bits", width * 8),
            Some("ERR_INVALID_BUFFER_SIZE"),
        ));
    }
    let mut bytes = view(buf);
    for chunk in bytes.chunks_mut(width) {
        chunk.reverse();
    }
    write_bytes(buf, 0, &bytes);
    Ok(())
}

/// Node's `IndexOfOffset`.
fn index_of_offset(length: i64, offset: i64, needle: i64, forward: bool) -> i64 {
    if offset < 0 {
        if offset + length >= 0 {
            length + offset
        } else if forward || needle == 0 {
            0
        } else {
            -1
        }
    } else if offset + needle <= length {
        offset
    } else if needle == 0 {
        length
    } else if forward {
        -1
    } else {
        length - 1
    }
}

/// Node's `SearchString`: the first match at or after `from` (or the last at or before it), by `unit` bytes.
fn search(haystack: &[u8], needle: &[u8], from: usize, forward: bool, unit: usize) -> i64 {
    let n = needle.len();
    if n > haystack.len() {
        return -1;
    }
    let last = haystack.len() - n;
    let matches = |i: usize| haystack[i..i + n] == *needle;
    if forward {
        let mut i = from;
        while i <= last {
            if matches(i) {
                return i as i64;
            }
            i += unit;
        }
    } else {
        let mut i = from.min(last) as i64;
        if unit == 2 {
            i -= i % 2;
        }
        while i >= 0 {
            if matches(i as usize) {
                return i;
            }
            i -= unit as i64;
        }
    }
    -1
}

/// `indexOf`/`lastIndexOf` (`bidirectionalIndexOf`).
fn index_of(buf: &BytesData, args: &[Arg], forward: bool) -> JsResult<f64> {
    let haystack = view(buf);
    let value = arg_at(args, 0);
    let mut encoding_arg = arg_at(args, 2);
    let offset = match arg_at(args, 1) {
        Arg::String(s) => {
            encoding_arg = Arg::String(s);
            f64::NAN
        }
        other => to_number(&other)?.clamp(-2_147_483_648.0, 2_147_483_647.0),
    };
    let len = haystack.len() as i64;
    let offset = if offset.is_nan() {
        if forward { 0 } else { len }
    } else {
        offset.trunc() as i64
    };
    if let Arg::Number(n) = value {
        let needle = to_bits(n) as u8;
        let at = index_of_offset(len, offset, 1, forward);
        if at <= -1 || len == 0 {
            return Ok(-1.0);
        }
        return Ok(search(&haystack, &[needle], at as usize, forward, 1) as f64);
    }
    let enc = match &encoding_arg {
        Arg::Undefined => Some(Encoding::Utf8),
        Arg::String(s) => Encoding::named(&s.to_rust()),
        _ => None,
    };
    let encoding_name = || match &encoding_arg {
        Arg::String(s) => s.to_rust(),
        Arg::Number(n) => number_text(*n),
        Arg::Bool(b) => b.to_string(),
        Arg::Null => "null".into(),
        _ => "undefined".into(),
    };
    let (needle, unit) = match &value {
        Arg::String(s) => {
            let Some(enc) = enc else {
                return Err(unknown_encoding(&encoding_name()));
            };
            let unit = if enc == Encoding::Utf16le { 2 } else { 1 };
            (encode(s.units(), enc), unit)
        }
        Arg::Bytes(b) => (view(b), if enc == Some(Encoding::Utf16le) { 2 } else { 1 }),
        other => {
            return Err(invalid_type(
                "value",
                "one of type number or string or an instance of Buffer or Uint8Array",
                other,
            ));
        }
    };
    let n = needle.len() as i64;
    let at = index_of_offset(len, offset, n, forward);
    if n == 0 {
        return Ok(at as f64);
    }
    if len == 0 || at <= -1 {
        return Ok(-1.0);
    }
    if (forward && n + at > len) || n > len {
        return Ok(-1.0);
    }
    if unit == 2 && (len < 2 || n < 2) {
        return Ok(-1.0);
    }
    let from = if unit == 2 {
        (at as usize / 2) * 2
    } else {
        at as usize
    };
    Ok(search(&haystack, &needle, from, forward, unit) as f64)
}

/// `write(string, offset, length, encoding)`.
fn write_string(buf: &BytesData, args: &[Arg]) -> JsResult<Value> {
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
pub(super) fn fill(buf: &BytesData, args: &[Arg]) -> JsResult<()> {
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
fn copy(buf: &BytesData, args: &[Arg]) -> JsResult<Value> {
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
fn compare(buf: &BytesData, args: &[Arg]) -> JsResult<Value> {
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

pub(super) fn host_method(name: &str, buf: &BytesData, args: &[Arg]) -> JsResult<Out> {
    Ok(Out::Value(match name {
        "compare" => compare(buf, args)?,
        "indexOf" => Value::Number(index_of(buf, args, true)?),
        "lastIndexOf" => Value::Number(index_of(buf, args, false)?),
        "includes" => Value::Bool(index_of(buf, args, true)? != -1.0),
        "write" => write_string(buf, args)?,
        "fill" => {
            fill(buf, args)?;
            return Ok(Out::This);
        }
        "copy" => copy(buf, args)?,
        "swap16" | "swap32" | "swap64" => {
            swap(
                buf,
                name[4..]
                    .parse::<usize>()
                    .expect("the name matched swap16, swap32 or swap64")
                    / 8,
            )?;
            return Ok(Out::This);
        }
        n if n.starts_with("read") => read_number(n, buf, args)?,
        n => write_number(n, buf, args)?,
    }))
}

// Read and write methods that take only numbers, delegated to the host Buffer as is.
pub(super) const NUMERIC: &[&str] = &[
    "readUInt8",
    "readUint8",
    "readInt8",
    "readUInt16LE",
    "readUint16LE",
    "readUInt16BE",
    "readUint16BE",
    "readInt16LE",
    "readInt16BE",
    "readUInt32LE",
    "readUint32LE",
    "readUInt32BE",
    "readUint32BE",
    "readInt32LE",
    "readInt32BE",
    "readFloatLE",
    "readFloatBE",
    "readDoubleLE",
    "readDoubleBE",
    "readUIntLE",
    "readUIntBE",
    "readUintLE",
    "readUintBE",
    "readIntLE",
    "readIntBE",
    "writeUInt8",
    "writeUint8",
    "writeInt8",
    "writeUInt16LE",
    "writeUint16LE",
    "writeUInt16BE",
    "writeUint16BE",
    "writeInt16LE",
    "writeInt16BE",
    "writeUInt32LE",
    "writeUint32LE",
    "writeUInt32BE",
    "writeUint32BE",
    "writeInt32LE",
    "writeInt32BE",
    "writeFloatLE",
    "writeFloatBE",
    "writeDoubleLE",
    "writeDoubleBE",
    "writeUIntLE",
    "writeUIntBE",
    "writeUintLE",
    "writeUintBE",
    "writeIntLE",
    "writeIntBE",
    "swap16",
    "swap32",
    "swap64",
];
