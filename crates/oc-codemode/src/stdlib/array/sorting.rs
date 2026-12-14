//! `Array.prototype.sort` and the shared [`sort_array`]: built-in string ordering or a stable merge sort with a
//! comparator.

use std::rc::Rc;

use futures::future::LocalBoxFuture;

use crate::interp::callback::{Callback, apply_collection_callback};
use crate::interp::coerce::{Hint, coerce_to_string, to_primitive};
use crate::interp::errors::{JsResult, invalid_data};
use crate::interp::references::is_opaque;
use crate::interp::{Rt, Site};
use crate::value::{JsStr, Value};

fn merge_sort(
    rt: Rt,
    apply: Rc<Callback>,
    items: Vec<Value>,
    site: Site,
) -> LocalBoxFuture<'static, JsResult<Vec<Value>>> {
    Box::pin(async move {
        if items.len() <= 1 {
            return Ok(items);
        }
        let midpoint = items.len() / 2;
        let mut left = items;
        let right = left.split_off(midpoint);
        let left = merge_sort(rt.clone(), apply.clone(), left, site).await?;
        let right = merge_sort(rt.clone(), apply.clone(), right, site).await?;
        let mut merged = Vec::with_capacity(left.len() + right.len());
        let (mut li, mut ri) = (0, 0);
        while li < left.len() && ri < right.len() {
            // Treat a NaN comparator result as equal to preserve stable ordering. The result is read as unary `+`
            // reads it (upstream 2.3.0's sort is program code): an object's valueOf/toString run, a promise or
            // other opaque value is refused.
            let result = apply(
                &rt,
                vec![left[li].clone(), right[ri].clone()],
                Value::Undefined,
                site,
            )
            .await?;
            let operand = to_primitive(&rt, &result, Hint::Number, site).await?;
            if is_opaque(&operand) {
                return Err(invalid_data("Unary operators require data values."));
            }
            let order = crate::stdlib::number::to_number(&operand)?;
            if order.is_nan() || order <= 0.0 {
                merged.push(left[li].clone());
                li += 1;
            } else {
                merged.push(right[ri].clone());
                ri += 1;
            }
        }
        merged.extend_from_slice(&left[li..]);
        merged.extend_from_slice(&right[ri..]);
        Ok(merged)
    })
}

/// Sorts a snapshot like `Array.prototype.sort` (see the module docs). Holes should be passed as `undefined`.
pub async fn sort_array(
    rt: &Rt,
    target: Vec<Value>,
    comparator: &Value,
    name: &str,
    site: Site,
) -> JsResult<Vec<Value>> {
    if comparator.is_undefined() {
        let mut keyed: Vec<(Option<JsStr>, Value)> = target
            .into_iter()
            .map(|v| {
                (
                    if v.is_undefined() {
                        None
                    } else {
                        Some(coerce_to_string(&v))
                    },
                    v,
                )
            })
            .collect();
        keyed.sort_by(|a, b| match (&a.0, &b.0) {
            (Some(x), Some(y)) => x.cmp(y),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        });
        return Ok(keyed.into_iter().map(|(_, v)| v).collect());
    }
    let apply = Rc::new(apply_collection_callback(comparator, name)?);
    let defined: Vec<Value> = target
        .iter()
        .filter(|v| !v.is_undefined())
        .cloned()
        .collect();
    let undefined_count = target.len() - defined.len();
    let mut sorted = merge_sort(rt.clone(), apply, defined, site).await?;
    sorted.extend(std::iter::repeat_n(Value::Undefined, undefined_count));
    Ok(sorted)
}
