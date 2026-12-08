//! Bounded reuse of dynamically supplied regular expressions, including invalid patterns.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, LazyLock};

use parking_lot::Mutex;
use regex::Regex;

type Compiled = Result<Arc<Regex>, regex::Error>;

struct Entries {
    values: HashMap<String, Compiled>,
    order: VecDeque<String>,
    bytes: usize,
}

struct Cache {
    entries: Mutex<Entries>,
    capacity: usize,
    source_bytes: usize,
}

impl Cache {
    fn new(capacity: usize, source_bytes: usize) -> Self {
        Self {
            entries: Mutex::new(Entries {
                values: HashMap::new(),
                order: VecDeque::new(),
                bytes: 0,
            }),
            capacity,
            source_bytes,
        }
    }

    fn get(&self, pattern: &str) -> Compiled {
        if let Some(value) = self.entries.lock().values.get(pattern).cloned() {
            return value;
        }
        // Compilation does not hold the cache lock: unrelated validations can continue.
        let compiled = Regex::new(pattern).map(Arc::new);
        if pattern.len() > self.source_bytes || self.capacity == 0 {
            return compiled;
        }
        let mut entries = self.entries.lock();
        if let Some(value) = entries.values.get(pattern) {
            return value.clone();
        }
        while entries.values.len() >= self.capacity
            || entries.bytes + pattern.len() > self.source_bytes
        {
            let Some(oldest) = entries.order.pop_front() else {
                break;
            };
            entries.bytes -= oldest.len();
            entries.values.remove(&oldest);
        }
        entries.bytes += pattern.len();
        entries.order.push_back(pattern.to_owned());
        entries.values.insert(pattern.to_owned(), compiled.clone());
        compiled
    }
}

static CACHE: LazyLock<Cache> = LazyLock::new(|| Cache::new(256, 1024 * 1024));

/// Compile a pattern or reuse its previous result. Entries are bounded by count and source bytes;
/// patterns too large for the cache are still validated normally without being retained.
pub fn get(pattern: &str) -> Result<Arc<Regex>, regex::Error> {
    CACHE.get(pattern)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reuses_valid_and_invalid_patterns_without_stale_results() {
        let cache = Cache::new(2, 64);
        let first = cache.get("^a$").unwrap();
        assert!(Arc::ptr_eq(&first, &cache.get("^a$").unwrap()));
        assert!(first.is_match("a"));
        assert!(!cache.get("^b$").unwrap().is_match("a"));
        assert!(cache.get("[").is_err());
        assert!(cache.get("[").is_err());
        assert_eq!(cache.entries.lock().values.len(), 2);
    }

    #[test]
    fn bounds_source_storage_and_does_not_retain_oversized_patterns() {
        let cache = Cache::new(10, 5);
        cache.get("aaa").unwrap();
        cache.get("bbb").unwrap();
        assert_eq!(cache.entries.lock().bytes, 3);
        assert_eq!(cache.entries.lock().values.len(), 1);
        assert!(cache.get("123456").unwrap().is_match("123456"));
        assert_eq!(cache.entries.lock().bytes, 3);
        assert_eq!(cache.entries.lock().values.len(), 1);
    }
}
