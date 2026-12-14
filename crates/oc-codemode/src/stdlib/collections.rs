//! `Map`, `Set`, `WeakMap`, `WeakSet`, and `Map.groupBy`/`Object.groupBy`. Port of `stdlib/collections.ts`.

use crate::interp::Rt;
use crate::interp::function::NResult;
use crate::object::{MapData, Obj, ObjKind, WeakData};
use crate::value::Value;
use std::cell::RefCell;

macro_rules! tri {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(e) => return NResult::err(e),
        }
    };
}

mod group_by;
mod map;
mod set;
mod weak;

pub use group_by::group_by;
pub use map::map_global;
pub use set::set_global;
pub use weak::{weak_map_global, weak_set_global};

fn map_data(o: &Obj) -> &RefCell<MapData> {
    match o.kind() {
        ObjKind::Map(m) | ObjKind::Set(m) => m,
        _ => unreachable!("map or set receiver"),
    }
}

fn weak_data(o: &Obj) -> &RefCell<WeakData> {
    match o.kind() {
        ObjKind::WeakMap(m) | ObjKind::WeakSet(m) => m,
        _ => unreachable!("weak collection receiver"),
    }
}

/// The first live entry at or after `from`, with its position (live iteration over tombstones).
fn entry_from(o: &Obj, from: usize) -> Option<(usize, Value, Value)> {
    let data = map_data(o).borrow();
    let mut i = from;
    while i < data.entries.len() {
        if let Some((k, v)) = &data.entries[i] {
            return Some((i, k.clone(), v.clone()));
        }
        i += 1;
    }
    None
}

/// Map/Set keys normalize -0 to +0.
fn normalize(value: Value) -> Value {
    if let Value::Number(n) = value
        && n == 0.0
    {
        Value::Number(0.0)
    } else {
        value
    }
}

fn set_add(o: &Obj, item: Value) {
    let item = normalize(item);
    let mut data = map_data(o).borrow_mut();
    if !data.has(&item) {
        data.set(item.clone(), item);
    }
}

fn new_set(rt: &Rt) -> Obj {
    Obj::new(
        Some(rt.builtins.set.clone()),
        ObjKind::Set(RefCell::new(MapData::default())),
    )
}

fn is_map(o: &Obj) -> bool {
    matches!(o.kind(), ObjKind::Map(_))
}

fn is_set(o: &Obj) -> bool {
    matches!(o.kind(), ObjKind::Set(_))
}
