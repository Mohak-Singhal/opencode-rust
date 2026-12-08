//! Permission wildcards shared by core, configuration, and shell analysis.
//!
//! Backslashes normalize to slashes, `*` and `?` match across line breaks, and a
//! trailing ` *` also matches an absent suffix. Repeated permission checks reuse
//! compiled regexes; the bounded cache never changes the result of a check.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, LazyLock};

use parking_lot::Mutex;
use regex::Regex;
use regress::Regex as JsRegex;

const CACHE_CAPACITY: usize = 256;
// A large one-off user pattern should not occupy the process cache.
const MAX_CACHED_PATTERN_BYTES: usize = 4096;

#[derive(Default)]
struct Cache {
    sensitive: HashMap<String, Arc<JsRegex>>,
    insensitive: HashMap<String, Arc<JsRegex>>,
    order: VecDeque<(String, bool)>,
}

impl Cache {
    fn entries(&self, ignore_case: bool) -> &HashMap<String, Arc<JsRegex>> {
        if ignore_case {
            &self.insensitive
        } else {
            &self.sensitive
        }
    }

    fn entries_mut(&mut self, ignore_case: bool) -> &mut HashMap<String, Arc<JsRegex>> {
        if ignore_case {
            &mut self.insensitive
        } else {
            &mut self.sensitive
        }
    }

    fn insert(&mut self, pattern: &str, ignore_case: bool, regex: Arc<JsRegex>) -> Arc<JsRegex> {
        // Compilation happens outside the lock. A concurrent caller may have
        // inserted the same pattern while this caller compiled it.
        if let Some(existing) = self.entries(ignore_case).get(pattern) {
            return existing.clone();
        }
        if self.order.len() == CACHE_CAPACITY {
            let (old, case) = self.order.pop_front().expect("cache is full");
            self.entries_mut(case).remove(&old);
        }
        self.order.push_back((pattern.to_owned(), ignore_case));
        self.entries_mut(ignore_case)
            .insert(pattern.to_owned(), regex.clone());
        regex
    }
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);
static NEVER: LazyLock<Regex> = LazyLock::new(|| Regex::new("$^").expect("valid regex"));

fn normalized(value: &str) -> Cow<'_, str> {
    if value.contains('\\') {
        Cow::Owned(value.replace('\\', "/"))
    } else {
        Cow::Borrowed(value)
    }
}

fn expression(pattern: &str) -> String {
    let mut escaped = String::with_capacity(pattern.len() * 2);
    // Escaping literal runs avoids allocating a String for every character and
    // also escapes Rust regex punctuation that is literal in JavaScript regexes.
    let mut start = 0;
    for (index, ch) in pattern.char_indices() {
        if ch != '*' && ch != '?' {
            continue;
        }
        escaped.push_str(&regex::escape(&pattern[start..index]));
        escaped.push_str(if ch == '*' { ".*" } else { "." });
        start = index + ch.len_utf8();
    }
    escaped.push_str(&regex::escape(&pattern[start..]));
    if let Some(stripped) = escaped.strip_suffix(" .*") {
        escaped = format!("{stripped}( .*)?");
    }
    format!("^{escaped}$")
}

fn js_canonicalize_non_unicode(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii() {
                return ch.to_ascii_uppercase();
            }
            // ECMAScript's non-u canonicalization uses one-code-point upper
            // mappings only. It keeps a character whose uppercase expands or
            // becomes ASCII (for example long s -> S), while BMP letters such
            // as é and É still compare equal. Astral scalars stay unchanged:
            // without `u`, JavaScript matches their UTF-16 surrogate units.
            let mut upper = ch.to_uppercase();
            let Some(mapped) = upper.next() else {
                return ch;
            };
            if upper.next().is_none() && !mapped.is_ascii() && mapped as u32 <= 0xFFFF {
                mapped
            } else {
                ch
            }
        })
        .collect()
}

fn build(pattern: &str, ignore_case: bool) -> JsRegex {
    // `regress`'s icase flag uses Unicode folding, which differs from
    // ECMAScript's non-u canonicalization; normalize source and input ourselves.
    let source = expression(pattern);
    let source = if ignore_case {
        js_canonicalize_non_unicode(&source)
    } else {
        source
    };
    // Upstream uses s/si without u: both the pattern and input are UTF-16
    // code units, including the two halves of an astral character.
    JsRegex::from_unicode(
        source.encode_utf16().map(u32::from),
        regress::Flags {
            icase: false,
            dot_all: true,
            ..Default::default()
        },
    )
    .expect("escaped wildcard is a valid JavaScript regex")
}

fn compiled(pattern: &str, ignore_case: bool) -> Arc<JsRegex> {
    let pattern = normalized(pattern);
    if pattern.len() > MAX_CACHED_PATTERN_BYTES {
        return Arc::new(build(&pattern, ignore_case));
    }
    if let Some(regex) = CACHE
        .lock()
        .entries(ignore_case)
        .get(pattern.as_ref())
        .cloned()
    {
        return regex;
    }
    let regex = Arc::new(build(&pattern, ignore_case));
    CACHE.lock().insert(&pattern, ignore_case, regex)
}

pub fn to_regex(pattern: &str) -> Regex {
    to_regex_case(pattern, false)
}

/// Rust regex view retained for callers needing the existing `Regex` API.
/// Permission checks use [`matches_case`] for JavaScript UTF-16 matching semantics.
pub fn to_regex_case(pattern: &str, ignore_case: bool) -> Regex {
    let flags = if cfg!(windows) || ignore_case {
        "(?si)"
    } else {
        "(?s)"
    };
    Regex::new(&format!("{flags}{}", expression(&normalized(pattern))))
        .unwrap_or_else(|_| NEVER.clone())
}

pub fn matches(input: &str, pattern: &str) -> bool {
    matches_case(input, pattern, cfg!(windows))
}

/// Match with an explicit case policy, as upstream's optional `ignoreCase` argument.
pub fn matches_case(input: &str, pattern: &str, ignore_case: bool) -> bool {
    if !pattern.is_empty() && pattern.bytes().all(|ch| ch == b'*') {
        return true;
    }
    let input = normalized(input);
    if !pattern.contains(['*', '?']) {
        let literal = normalized(pattern);
        if !ignore_case {
            return input == literal;
        }
        if input.is_ascii() && literal.is_ascii() {
            return input.eq_ignore_ascii_case(&literal);
        }
    }
    let input = if ignore_case {
        Cow::Owned(js_canonicalize_non_unicode(&input))
    } else {
        input
    };
    let regex = compiled(pattern, ignore_case);
    if input.is_ascii() {
        regex.find_ascii(&input).is_some()
    } else {
        let units: Vec<u16> = input.encode_utf16().collect();
        regex.find_from_ucs2(&units, 0).next().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upstream_permission_cases() {
        // Cases from plugin-browser/test/wildcard.test.ts, which pins the same
        // matching semantics as core/src/util/wildcard.ts.
        for (input, pattern, expected) in [
            ("tabs.list", "*", true),
            ("", "*", true),
            ("tabs.", "tabs.*", true),
            ("files.upload", "tabs.*", false),
            ("a/b/c.env", "*.env", true),
            ("first\nsecond", "first*", true),
            ("tabs.open", "tabs.ope?", true),
            ("tabs.ope", "tabs.ope?", false),
            ("tabs.opens", "tabs.ope?", false),
            ("git push", "git push *", true),
            ("git push origin dev", "git push *", true),
            ("git pushx", "git push *", false),
            ("git pushx", "git push*", true),
            ("C:\\Users\\x\\project\\a.ts", "C:/Users/x/project/*", true),
            ("C:/Users/x/project/a.ts", "C:\\Users\\x\\*", true),
            ("C:\\Users\\y\\a.ts", "C:/Users/x/*", false),
            ("browser", "b.owser", false),
            ("b.owser", "b.owser", true),
            ("a+b(c)[d]{e}|f^g$h", "a+b(c)[d]{e}|f^g$h", true),
            ("a-b#c&d~e", "a-b#c&d~e", true),
            ("browsers", "browser", false),
            ("a browser", "browser", false),
            ("", "", true),
            ("x", "", false),
        ] {
            assert_eq!(
                matches(input, pattern),
                expected,
                "{pattern:?} on {input:?}"
            );
        }
        assert!(matches_case(".OPENCODE/x", ".opencode/*", true));
        assert!(matches_case("Tabs.List", "tabs.list", true));
        assert_eq!(matches("Tabs.List", "tabs.list"), cfg!(windows));
    }

    #[test]
    fn javascript_non_unicode_regex_semantics() {
        // Expected values independently checked against the local upstream
        // wildcard.ts expression using a JavaScript engine.
        for (input, pattern, ignore_case, expected) in [
            ("😀", "?", false, false),
            ("😀", "??", false, true),
            ("😀", "😀", false, true),
            ("a😀z", "a??z", false, true),
            ("K", "k", true, false),
            ("ſ", "s", true, false),
            ("é", "É", true, true),
            ("Tabs.List", "tabs.list", false, false),
            ("foo\n", "foo", false, false),
            ("foo\r", "foo", false, false),
            ("foo\u{2028}", "foo", false, false),
            ("foo\r\n", "foo", false, false),
        ] {
            assert_eq!(
                matches_case(input, pattern, ignore_case),
                expected,
                "{pattern:?} on {input:?}, ignore_case={ignore_case}"
            );
        }
    }

    #[test]
    fn normalized_patterns_reuse_compilation() {
        let a = compiled("cache-test\\path\\*", false);
        let b = compiled("cache-test/path/*", false);
        assert!(Arc::ptr_eq(&a, &b));
        assert!(!Arc::ptr_eq(&a, &compiled("cache-test/path/*", true)));
    }

    #[test]
    fn eviction_is_bounded_and_keeps_case_variants_distinct() {
        // An isolated cache makes this assertion independent of parallel tests.
        let mut cache = Cache::default();
        let regex = Arc::new(JsRegex::new("a").unwrap());
        for i in 0..CACHE_CAPACITY {
            cache.insert(&format!("pattern-{i}"), false, regex.clone());
        }
        cache.insert("pattern-0", true, regex.clone());
        assert_eq!(cache.order.len(), CACHE_CAPACITY);
        assert_eq!(
            cache.sensitive.len() + cache.insensitive.len(),
            CACHE_CAPACITY
        );
        assert!(!cache.sensitive.contains_key("pattern-0"));
        assert!(cache.insensitive.contains_key("pattern-0"));
        assert!(cache.sensitive.contains_key("pattern-1"));
        let existing = cache.insert("pattern-1", false, Arc::new(JsRegex::new("b").unwrap()));
        assert!(Arc::ptr_eq(&existing, &regex));
        assert_eq!(cache.order.len(), CACHE_CAPACITY);
    }

    #[test]
    fn large_patterns_are_not_retained() {
        let pattern = "x".repeat(MAX_CACHED_PATTERN_BYTES + 1);
        assert!(matches(&pattern, &pattern));
        assert!(!CACHE.lock().entries(cfg!(windows)).contains_key(&pattern));
    }
}
