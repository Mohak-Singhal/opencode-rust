//! `URL`, `URLSearchParams`, and the URI helpers. Port of `stdlib/url.ts`.
//!
//! Upstream wraps the host's WHATWG `URL` and `URLSearchParams`; here the `url` crate is the WHATWG parser (its
//! `quirks` module is the JS getter/setter API) and the search-parameter list is kept as USV strings, serialized
//! as `application/x-www-form-urlencoded` exactly like JS. A URL's `searchParams` is linked both ways: mutating the
//! parameters rewrites the URL's query, and setting `href` or `search` re-parses the parameter list.

use std::cell::RefCell;
use std::rc::Rc;

use url::Url;

use crate::object::Obj;

mod search_params;
mod uri;
mod url_object;

pub use search_params::{params_cursor, read_pairs, url_search_params_global};
pub use uri::uri_global;
pub use url_object::{search_params_value, url_global, url_value};

// ---------------------------------------------------------------------------------------------------------------
// URLSearchParams storage

/// The list behind a `URLSearchParams`, optionally linked to the URL whose query it mirrors.
pub struct SearchParams {
    /// Name/value pairs as USV strings (lone surrogates already replaced, as WebIDL's USVString conversion does).
    pub list: RefCell<Vec<(String, String)>>,
    url: RefCell<Option<Rc<RefCell<Url>>>>,
}

impl SearchParams {
    pub fn new(list: Vec<(String, String)>) -> Rc<SearchParams> {
        Rc::new(SearchParams {
            list: RefCell::new(list),
            url: RefCell::new(None),
        })
    }

    /// `application/x-www-form-urlencoded` serialization (`params.toString()`).
    pub fn serialize(&self) -> String {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        for (name, value) in self.list.borrow().iter() {
            serializer.append_pair(name, value);
        }
        serializer.finish()
    }

    pub fn pairs(&self) -> Vec<(String, String)> {
        self.list.borrow().clone()
    }

    pub fn teardown(&self) -> Box<dyn std::any::Any> {
        Box::new(self.url.borrow_mut().take())
    }

    /// The URLSearchParams update steps: write the serialization back to the linked URL's query.
    fn update(&self) {
        let linked = self.url.borrow().clone();
        if let Some(url) = linked {
            let serialized = self.serialize();
            url.borrow_mut().set_query(if serialized.is_empty() {
                None
            } else {
                Some(&serialized)
            });
        }
    }

    fn reparse(&self, url: &Url) {
        *self.list.borrow_mut() = url.query().map(parse_query).unwrap_or_default();
    }
}

/// The `application/x-www-form-urlencoded` parser.
fn parse_query(input: &str) -> Vec<(String, String)> {
    url::form_urlencoded::parse(input.as_bytes())
        .into_owned()
        .collect()
}

/// Code-unit order, as JS compares strings (`URLSearchParams.sort` sorts by UTF-16 code units).
fn compare_utf16(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

// ---------------------------------------------------------------------------------------------------------------
// URL storage

/// A `URL`: the parsed record and its linked `searchParams` object.
pub struct UrlData {
    url: Rc<RefCell<Url>>,
    params: Rc<SearchParams>,
    params_obj: RefCell<Option<Obj>>,
}

impl UrlData {
    pub fn href(&self) -> String {
        self.url.borrow().as_str().to_string()
    }
    pub fn teardown(&self) -> Box<dyn std::any::Any> {
        Box::new(self.params_obj.borrow_mut().take())
    }
}
