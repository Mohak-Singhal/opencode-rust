//! Nested calls: marking a call as made by a parent so its requests show on the parent row.

use super::types::Source;
use parking_lot::Mutex;
use std::collections::HashMap;

/// Calls made by another call, such as the calls inside a Code Mode program, by ID: the parent each one's requests
/// show on (2.3.1, #64324). Call IDs are unique across the process.
static PARENTS: std::sync::LazyLock<Mutex<HashMap<String, String>>> =
    std::sync::LazyLock::new(Default::default);

/// `Permission.nested`: marks `call` as made by `parent`. It has an ID of its own but no row, so until the guard is
/// dropped, requests naming it as their source show on `parent`'s row.
pub fn nested(call: &str, parent: &str) -> Nested {
    PARENTS.lock().insert(call.to_string(), parent.to_string());
    Nested(call.to_string())
}

/// The call whose row a nested call's requests show on, while it is marked; see [`nested`].
pub fn nested_parent(call: &str) -> Option<String> {
    PARENTS.lock().get(call).cloned()
}

/// Keeps a call marked as nested; see [`nested`].
pub struct Nested(String);

impl Drop for Nested {
    fn drop(&mut self) {
        PARENTS.lock().remove(&self.0);
    }
}

/// The row a request's source shows on: a nested call's parent's.
pub(super) fn row(source: &Option<Source>) -> Option<Source> {
    let source = source.as_ref()?;
    let parent = PARENTS.lock().get(&source.id).cloned();
    Some(match parent {
        Some(id) => Source {
            id,
            ..source.clone()
        },
        None => source.clone(),
    })
}
