//! The `Array.prototype` method implementations (join, search, slice/splice, sort, fill, flatMap, ...).

use super::{
    array_element, dense_of, items_of, mutable, opt_number, read_items, relative, splice_list,
    this_array, with_items, wrap, wrap_dense,
};
use crate::interp::callback::{apply_collection_callback, invoke};
use crate::interp::coerce::{Hint, coerce_to_string, with_primitives};
use crate::interp::errors::range_error;
use crate::interp::function::{NResult, arg};
use crate::interp::limits::{MAX_STRING_LENGTH, check_array_length, check_string_length};
use crate::interp::references::reject_circular_insertion;
use crate::interp::{Rt, Site};
use crate::object::get;
use crate::value::{JsStr, Value};

pub(super) fn array_join(rt: &Rt, site: Site, this: Value, args: Vec<Value>) -> NResult {
    // Holes and nullish elements join as empty strings.
    let target = tri!(this_array(&this, "join"));
    let separator = match arg(&args, 0) {
        Value::Undefined => Value::str(","),
        other => other,
    };
    let mut values = vec![separator];
    values.extend(items_of(&target).into_iter().map(|item| match item {
        None | Some(Value::Undefined) | Some(Value::Null) => Value::String(JsStr::empty()),
        Some(v) => v,
    }));
    with_primitives(rt, site, vec![Hint::String], values, |primitives| {
        let separator = coerce_to_string(&primitives[0]);
        let mut out: Vec<u16> = Vec::new();
        for (i, item) in primitives[1..].iter().enumerate() {
            if i > 0 {
                out.extend_from_slice(separator.units());
            }
            out.extend_from_slice(coerce_to_string(item).units());
            if out.len() > MAX_STRING_LENGTH {
                check_string_length(out.len())?;
            }
        }
        check_string_length(out.len())?;
        Ok(Value::String(JsStr::from_units(out)))
    })
}

pub(super) fn array_to_string(rt: &Rt, site: Site, this: Value, _args: Vec<Value>) -> NResult {
    let target = tri!(this_array(&this, "toString"));
    let values: Vec<Value> = items_of(&target)
        .into_iter()
        .map(|item| match item {
            None | Some(Value::Undefined) | Some(Value::Null) => Value::String(JsStr::empty()),
            Some(v) => v,
        })
        .collect();
    with_primitives(rt, site, vec![Hint::String], values, |primitives| {
        let mut out: Vec<u16> = Vec::new();
        for (i, item) in primitives.iter().enumerate() {
            if i > 0 {
                out.push(b',' as u16);
            }
            out.extend_from_slice(coerce_to_string(item).units());
        }
        Ok(Value::String(JsStr::from_units(out)))
    })
}

pub(super) fn array_includes(_rt: &Rt, _site: Site, this: Value, args: Vec<Value>) -> NResult {
    let target = tri!(this_array(&this, "includes"));
    let needle = arg(&args, 0);
    let from = tri!(opt_number(&arg(&args, 1))).unwrap_or(0.0);
    NResult::ok(read_items(&target, |items| {
        let len = items.len();
        if len == 0 || from == f64::INFINITY {
            return false;
        }
        let start = if from >= 0.0 {
            from.min(len as f64) as usize
        } else {
            (len as f64 + from).max(0.0) as usize
        };
        items[start..].iter().any(|item| match item {
            Some(v) => v.same_value_zero(&needle),
            None => needle.is_undefined(),
        })
    }))
}

pub(super) fn array_index_of(_rt: &Rt, _site: Site, this: Value, args: Vec<Value>) -> NResult {
    let target = tri!(this_array(&this, "indexOf"));
    let needle = arg(&args, 0);
    let from = tri!(opt_number(&arg(&args, 1))).unwrap_or(0.0);
    NResult::ok(read_items(&target, |items| {
        let len = items.len();
        if len == 0 || from == f64::INFINITY {
            return -1.0;
        }
        let start = if from >= 0.0 {
            from.min(len as f64) as usize
        } else {
            (len as f64 + from).max(0.0) as usize
        };
        for (i, item) in items.iter().enumerate().skip(start) {
            if let Some(v) = item
                && v.strict_equals(&needle)
            {
                return i as f64;
            }
        }
        -1.0
    }))
}

pub(super) fn array_last_index_of(_rt: &Rt, _site: Site, this: Value, args: Vec<Value>) -> NResult {
    let target = tri!(this_array(&this, "lastIndexOf"));
    let needle = arg(&args, 0);
    // An explicit undefined is a fromIndex of 0, unlike omitting it.
    let from = if args.len() < 2 {
        None
    } else {
        Some(tri!(opt_number(&arg(&args, 1))).unwrap_or(0.0))
    };
    NResult::ok(read_items(&target, |items| {
        let len = items.len();
        if len == 0 {
            return -1.0;
        }
        let n = from.unwrap_or(len as f64 - 1.0);
        if n == f64::NEG_INFINITY {
            return -1.0;
        }
        let k = if n >= 0.0 {
            n.min(len as f64 - 1.0)
        } else {
            len as f64 + n
        };
        if k < 0.0 {
            return -1.0;
        }
        let mut i = k as usize as isize;
        while i >= 0 {
            if let Some(v) = &items[i as usize]
                && v.strict_equals(&needle)
            {
                return i as f64;
            }
            i -= 1;
        }
        -1.0
    }))
}

pub(super) fn array_at(_rt: &Rt, _site: Site, this: Value, args: Vec<Value>) -> NResult {
    let target = tri!(this_array(&this, "at"));
    let n = tri!(opt_number(&arg(&args, 0))).unwrap_or(0.0);
    NResult::ok(read_items(&target, |items| {
        let len = items.len() as f64;
        let k = if n >= 0.0 { n } else { len + n };
        if k < 0.0 || k >= len {
            Value::Undefined
        } else {
            items[k as usize].clone().unwrap_or_default()
        }
    }))
}

pub(super) fn array_slice(rt: &Rt, _site: Site, this: Value, args: Vec<Value>) -> NResult {
    let target = tri!(this_array(&this, "slice"));
    let start = tri!(opt_number(&arg(&args, 0)));
    let end = tri!(opt_number(&arg(&args, 1)));
    let sliced = read_items(&target, |items| {
        let len = items.len();
        let from = relative(start.unwrap_or(0.0), len);
        let to = end.map(|e| relative(e, len)).unwrap_or(len);
        if to <= from {
            Vec::new()
        } else {
            items[from..to].to_vec()
        }
    });
    NResult::ok(wrap(rt, sliced))
}

pub(super) fn array_concat(rt: &Rt, _site: Site, this: Value, args: Vec<Value>) -> NResult {
    let target = tri!(this_array(&this, "concat"));
    let mut joined = items_of(&target);
    let total = joined.len()
        + args
            .iter()
            .map(|item| match item {
                Value::Object(o) if o.is_array() => o.array_len(),
                _ => 1,
            })
            .sum::<usize>();
    tri!(check_array_length(total as f64));
    for item in args {
        match &item {
            Value::Object(o) if o.is_array() => joined.extend(items_of(o)),
            _ => joined.push(Some(item)),
        }
    }
    NResult::ok(wrap(rt, joined))
}

pub(super) fn array_sort(rt: &Rt, site: Site, this: Value, args: Vec<Value>) -> NResult {
    let target = tri!(this_array(&this, "sort"));
    tri!(mutable(&target, None));
    let items = items_of(&target);
    let length = items.len();
    let hole_count = items.iter().filter(|i| i.is_none()).count();
    let item_count = length - hole_count;
    let values: Vec<Value> = items.into_iter().map(Option::unwrap_or_default).collect();
    let comparator = arg(&args, 0);
    let rt = rt.clone();
    NResult::future(async move {
        let sorted = sort_array(&rt, values, &comparator, "Array.sort", site).await?;
        with_items(&target, |items| {
            for (index, item) in sorted.into_iter().take(item_count).enumerate() {
                if index >= items.len() {
                    items.resize(index + 1, None);
                }
                items[index] = Some(item);
            }
            for index in item_count..item_count + hole_count {
                if index < items.len() {
                    items[index] = None;
                }
            }
        });
        Ok(Value::Object(target))
    })
}

pub(super) fn array_with(rt: &Rt, _site: Site, this: Value, args: Vec<Value>) -> NResult {
    let target = tri!(this_array(&this, "with"));
    let mut copied = dense_of(&target);
    let index = tri!(opt_number(&arg(&args, 0))).unwrap_or(0.0);
    let len = copied.len() as f64;
    let resolved = if index < 0.0 { len + index } else { index };
    if resolved < 0.0 || resolved >= len {
        return NResult::err(range_error("Array.with index is out of range."));
    }
    copied[resolved as usize] = arg(&args, 1);
    NResult::ok(wrap_dense(rt, copied))
}

pub(super) fn array_push(_rt: &Rt, _site: Site, this: Value, args: Vec<Value>) -> NResult {
    let target = tri!(this_array(&this, "push"));
    tri!(mutable(&target, Some(args.len() as i64)));
    // Validate all insertions before mutating to avoid partial cyclic updates.
    for item in &args {
        tri!(reject_circular_insertion(
            &target,
            item,
            "Array.push result"
        ));
    }
    let length = with_items(&target, |items| {
        items.extend(args.into_iter().map(Some));
        items.len()
    });
    NResult::ok(length as f64)
}

pub(super) fn array_unshift(_rt: &Rt, _site: Site, this: Value, args: Vec<Value>) -> NResult {
    let target = tri!(this_array(&this, "unshift"));
    tri!(mutable(&target, Some(args.len() as i64)));
    for item in &args {
        tri!(reject_circular_insertion(
            &target,
            item,
            "Array.unshift result"
        ));
    }
    let length = with_items(&target, |items| {
        items.splice(0..0, args.into_iter().map(Some));
        items.len()
    });
    NResult::ok(length as f64)
}

pub(super) fn array_splice(rt: &Rt, _site: Site, this: Value, args: Vec<Value>) -> NResult {
    let target = tri!(this_array(&this, "splice"));
    let length = target.array_len();
    let start = tri!(opt_number(&arg(&args, 0))).unwrap_or(0.0);
    let from = relative(start, length);
    let delete_count = if args.len() == 1 {
        length - from
    } else {
        tri!(opt_number(&arg(&args, 1)))
            .unwrap_or(0.0)
            .max(0.0)
            .min((length - from) as f64) as usize
    };
    let inserted: Vec<Value> = args.get(2..).map(|s| s.to_vec()).unwrap_or_default();
    for item in &inserted {
        tri!(reject_circular_insertion(
            &target,
            item,
            "Array.splice result"
        ));
    }
    tri!(mutable(
        &target,
        Some(inserted.len() as i64 - delete_count as i64)
    ));
    let removed = with_items(&target, |items| {
        // Program code ran nowhere since `length` was read, but stay in bounds regardless.
        let from = from.min(items.len());
        let end = (from + delete_count).min(items.len());
        items
            .splice(from..end, inserted.into_iter().map(Some))
            .collect::<Vec<_>>()
    });
    NResult::ok(wrap(rt, removed))
}

pub(super) fn array_to_spliced(rt: &Rt, _site: Site, this: Value, args: Vec<Value>) -> NResult {
    let target = tri!(this_array(&this, "toSpliced"));
    let mut copied = dense_of(&target);
    if args.is_empty() {
        return NResult::ok(wrap_dense(rt, copied));
    }
    let start = tri!(opt_number(&arg(&args, 0))).unwrap_or(0.0);
    if args.len() == 1 {
        splice_list(&mut copied, start, None, Vec::new());
    } else {
        let count = tri!(opt_number(&arg(&args, 1))).unwrap_or(0.0);
        splice_list(&mut copied, start, Some(count), args[2..].to_vec());
    }
    NResult::ok(wrap_dense(rt, copied))
}

pub(super) fn array_fill(_rt: &Rt, _site: Site, this: Value, args: Vec<Value>) -> NResult {
    let target = tri!(this_array(&this, "fill"));
    tri!(mutable(&target, None));
    let value = arg(&args, 0);
    tri!(reject_circular_insertion(
        &target,
        &value,
        "Array.fill result"
    ));
    let start = tri!(opt_number(&arg(&args, 1)));
    let end = tri!(opt_number(&arg(&args, 2)));
    with_items(&target, |items| {
        let len = items.len();
        let from = relative(start.unwrap_or(0.0), len);
        let to = end.map(|e| relative(e, len)).unwrap_or(len);
        for item in items.iter_mut().take(to).skip(from) {
            *item = Some(value.clone());
        }
    });
    NResult::ok(Value::Object(target))
}

pub(super) fn array_copy_within(_rt: &Rt, _site: Site, this: Value, args: Vec<Value>) -> NResult {
    let target = tri!(this_array(&this, "copyWithin"));
    tri!(mutable(&target, None));
    let to = tri!(opt_number(&arg(&args, 0))).unwrap_or(0.0);
    let start = tri!(opt_number(&arg(&args, 1))).unwrap_or(0.0);
    let end = tri!(opt_number(&arg(&args, 2)));
    with_items(&target, |items| {
        let len = items.len();
        let to = relative(to, len);
        let from = relative(start, len);
        let last = end.map(|e| relative(e, len)).unwrap_or(len);
        let count = last.saturating_sub(from).min(len - to);
        if count > 0 {
            let source: Vec<Option<Value>> = items[from..from + count].to_vec();
            items[to..to + count].clone_from_slice(&source);
        }
    });
    NResult::ok(Value::Object(target))
}

pub(super) fn array_to_locale_string(
    rt: &Rt,
    site: Site,
    this: Value,
    _args: Vec<Value>,
) -> NResult {
    let target = tri!(this_array(&this, "toLocaleString"));
    let values = dense_of(&target);
    let rt = rt.clone();
    NResult::future(async move {
        let mut out: Vec<u16> = Vec::new();
        for (i, item) in values.iter().enumerate() {
            if i > 0 {
                out.push(b',' as u16);
            }
            if item.is_nullish() {
                continue;
            }
            let shown = invoke(
                &rt,
                item,
                "toLocaleString",
                "Array.prototype.toLocaleString",
                site,
            )
            .await?;
            out.extend_from_slice(coerce_to_string(&shown).units());
        }
        Ok(Value::String(JsStr::from_units(out)))
    })
}

pub(super) fn array_flat_map(rt: &Rt, site: Site, this: Value, args: Vec<Value>) -> NResult {
    let target = tri!(this_array(&this, "flatMap"));
    let apply = tri!(apply_collection_callback(&arg(&args, 0), "Array.flatMap"));
    let this_arg = arg(&args, 1);
    let rt = rt.clone();
    NResult::future(async move {
        let length = target.array_len();
        let mut values = Vec::new();
        for index in 0..length {
            let Some(item) = array_element(&target, index) else {
                continue;
            };
            let mapped = apply(
                &rt,
                vec![
                    item,
                    Value::Number(index as f64),
                    Value::Object(target.clone()),
                ],
                this_arg.clone(),
                site,
            )
            .await?;
            match &mapped {
                // Holes are skipped, as flattening does; they never become undefined.
                Value::Object(o) if o.is_array() => {
                    values.extend((0..o.array_len()).filter_map(|i| array_element(o, i)))
                }
                _ => values.push(mapped),
            }
        }
        Ok(wrap_dense(&rt, values))
    })
}
