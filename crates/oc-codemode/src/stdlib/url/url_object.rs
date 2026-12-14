//! `URL` objects: construction and parsing, the WHATWG getters and setters, and the `URL` global.

use std::cell::RefCell;
use std::rc::Rc;

use url::{Position, Url};

use super::{SearchParams, UrlData, parse_query};
use crate::interp::Rt;
use crate::interp::coerce::coerce_to_string;
use crate::interp::errors::{JsResult, type_error};
use crate::interp::function::{
    Method, NResult, NativeFn, arg, constructor, method, methods, prototype_from, receiver,
    requires_new,
};
use crate::object::{Getter, Obj, ObjKind, Setter, define_accessor};
use crate::value::Value;

fn make_url(rt: &Rt, proto: Obj, parsed: Url) -> Obj {
    let list = parsed.query().map(parse_query).unwrap_or_default();
    let url = Rc::new(RefCell::new(parsed));
    let params = Rc::new(SearchParams {
        list: RefCell::new(list),
        url: RefCell::new(Some(url.clone())),
    });
    let params_obj = Obj::new(
        Some(rt.builtins.url_search_params.clone()),
        ObjKind::URLSearchParams(params.clone()),
    );
    Obj::new(
        Some(proto),
        ObjKind::URL(UrlData {
            url,
            params,
            params_obj: RefCell::new(Some(params_obj)),
        }),
    )
}

fn parse_url(input: &str, base: Option<&str>) -> Option<Url> {
    let base = match base {
        Some(b) => Some(Url::parse(b).ok()?),
        None => None,
    };
    let mut url = Url::options().base_url(base.as_ref()).parse(input).ok()?;
    encode_path_carets(&mut url);
    Some(url)
}

/// A URL argument: a URL is its href, anything else stringifies without program code.
fn url_argument(value: &Value) -> String {
    if let Value::Object(o) = value
        && let ObjKind::URL(u) = o.kind()
    {
        return u.href();
    }
    coerce_to_string(value).to_rust()
}

/// A URL value for a host href (extensions); an unparsable href is the constructor's TypeError.
pub fn url_value(rt: &Rt, href: &str) -> JsResult<Value> {
    match parse_url(href, None) {
        Some(parsed) => Ok(Value::Object(make_url(rt, rt.builtins.url.clone(), parsed))),
        None => Err(type_error("new URL(...) received an invalid URL.")),
    }
}

/// A URLSearchParams value for host pairs (extensions).
pub fn search_params_value(rt: &Rt, pairs: Vec<(String, String)>) -> Value {
    Value::Object(Obj::new(
        Some(rt.builtins.url_search_params.clone()),
        ObjKind::URLSearchParams(SearchParams::new(pairs)),
    ))
}

const URL_PROPERTIES: [&str; 11] = [
    "href", "origin", "protocol", "username", "password", "host", "hostname", "port", "pathname",
    "search", "hash",
];

fn url_receiver(this: &Value, name: &str) -> JsResult<Obj> {
    receiver(this, &format!("URL.prototype.{name}"), |o| {
        matches!(o.kind(), ObjKind::URL(_))
    })
}

fn with_url<T>(o: &Obj, f: impl FnOnce(&UrlData) -> T) -> T {
    match o.kind() {
        ObjKind::URL(u) => f(u),
        _ => unreachable!("receiver checked"),
    }
}

fn read_property(url: &Url, name: &str) -> String {
    use url::quirks;
    match name {
        "href" => quirks::href(url).to_string(),
        "origin" => origin(url),
        "protocol" => quirks::protocol(url).to_string(),
        "username" => quirks::username(url).to_string(),
        "password" => quirks::password(url).to_string(),
        "host" => quirks::host(url).to_string(),
        "hostname" => quirks::hostname(url).to_string(),
        "port" => quirks::port(url).to_string(),
        "pathname" => quirks::pathname(url).to_string(),
        "search" => quirks::search(url).to_string(),
        _ => quirks::hash(url).to_string(),
    }
}

/// Runs a JS URL setter; only `href` rejects a value (the others ignore what they cannot apply, as in JS). The
/// `host`, `hostname`, and `protocol` setters follow WebKit (Bun's URL) where it departs from the `url` crate.
fn write_property(url: &mut Url, name: &str, value: &str) -> Result<(), ()> {
    use url::quirks;
    match name {
        "href" => quirks::set_href(url, value).map_err(|_| ())?,
        "protocol" => set_protocol(url, value),
        "username" => {
            let _ = quirks::set_username(url, value);
        }
        "password" => {
            let _ = quirks::set_password(url, value);
        }
        "host" => set_host(url, value, true),
        "hostname" => set_host(url, value, false),
        "port" => {
            let _ = quirks::set_port(url, value);
        }
        "pathname" => quirks::set_pathname(url, value),
        "search" => quirks::set_search(url, value),
        _ => quirks::set_hash(url, value),
    }
    encode_path_carets(url);
    Ok(())
}

/// The origin serialization, with WebKit's departures: `ftps:` URLs have a tuple origin, and a `blob:` URL around a
/// `file:` URL is `file://` while one around another `blob:` URL is opaque.
fn origin(url: &Url) -> String {
    if url.scheme() == "ftps" {
        return match url.host_str() {
            Some(host) => match url.port() {
                Some(port) => format!("ftps://{host}:{port}"),
                None => format!("ftps://{host}"),
            },
            None => "ftps:".to_string(),
        };
    }
    if url.scheme() == "blob"
        && let Ok(inner) = Url::parse(url.path())
    {
        match inner.scheme() {
            "ftps" | "http" | "https" | "ws" | "wss" | "ftp" => return origin(&inner),
            "file" => return "file://".to_string(),
            "blob" => return "null".to_string(),
            _ => {}
        }
    }
    url::quirks::origin(url)
}

fn is_special(scheme: &str) -> bool {
    matches!(scheme, "http" | "https" | "ws" | "wss" | "ftp" | "file")
}

/// Where WebKit (Bun's URL) serializes differently from the `url` crate: it percent-encodes `^` in hierarchical
/// paths, and it encodes the last trailing space of an opaque path followed by a query or fragment instead of
/// keeping it.
fn encode_path_carets(url: &mut Url) {
    if url.cannot_be_a_base() {
        if url.path().ends_with(' ') && (url.query().is_some() || url.fragment().is_some()) {
            let end = url[..Position::AfterPath].len();
            let href = url.as_str();
            if let Ok(parsed) = Url::parse(&format!("{}%20{}", &href[..end - 1], &href[end..])) {
                *url = parsed;
            }
        }
    } else if url.path().contains('^') {
        let path = url.path().replace('^', "%5E");
        url.set_path(&path);
    }
}

/// The `protocol` setter. Unlike the `url` crate, WebKit lets a special URL without credentials or a port become a
/// `file:` URL.
fn set_protocol(url: &mut Url, value: &str) {
    let _ = url::quirks::set_protocol(url, value);
    let cleaned: String = value
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    let scheme = cleaned.split(':').next().unwrap_or("").to_ascii_lowercase();
    if scheme == "file"
        && url.scheme() != "file"
        && is_special(url.scheme())
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
    {
        let rest = &url.as_str()[url.scheme().len()..];
        if let Ok(parsed) = Url::parse(&format!("file{rest}")) {
            *url = parsed;
        }
    }
}

/// The `host` (`with_port`) and `hostname` setters as WebKit applies them: the value ends at the first path, query,
/// or fragment delimiter; for `host`, a port is the run of digits after the last colon (an IPv6 address aside),
/// a default port leaves the current port alone, an out-of-range one clears it, and stray colons ignore the value.
fn set_host(url: &mut Url, value: &str, with_port: bool) {
    use url::quirks;
    if url.cannot_be_a_base() {
        return;
    }
    let special = is_special(url.scheme());
    let end = value
        .find(|c| matches!(c, '/' | '?' | '#') || (special && c == '\\'))
        .unwrap_or(value.len());
    let value = &value[..end];
    if url.scheme() == "file" {
        // A file URL has no port; its host may be empty.
        let mut host = value;
        if with_port
            && let Some(colon) = value.rfind(':')
            && value.rfind(']').is_none_or(|b| b < colon)
        {
            // A file URL cannot take a port: a numeric one (or a missing host) ignores the value.
            if colon == 0 || value[colon + 1..].starts_with(|c: char| c.is_ascii_digit()) {
                return;
            }
            host = &value[..colon];
        }
        let host: String = host
            .chars()
            .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
            .collect();
        let _ = quirks::set_hostname(url, &host);
        return;
    }
    if !with_port && value.starts_with('[') && value.contains("]:") {
        // WebKit splices a bracketed host with a port into a port-less URL and re-parses it.
        if url.port().is_none() {
            let spliced = format!(
                "{}{value}{}",
                &url[..Position::BeforeHost],
                &url[Position::AfterHost..]
            );
            if let Ok(parsed) = Url::parse(&spliced) {
                *url = parsed;
            }
        }
        return;
    }
    if !with_port {
        let _ = quirks::set_hostname(url, value);
        return;
    }
    let Some(colon) = value.rfind(':') else {
        let _ = quirks::set_host(url, value);
        return;
    };
    let bracket = value.rfind(']');
    if bracket.is_some_and(|b| b > colon) {
        let _ = quirks::set_host(url, value);
        return;
    }
    let host = &value[..colon];
    if host.contains(':') && bracket.is_none() {
        return;
    }
    if quirks::set_hostname(url, host).is_err() {
        return;
    }
    let digits: String = value[colon + 1..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        return;
    }
    let trimmed = digits.trim_start_matches('0');
    let port = if trimmed.len() > 5 {
        None
    } else {
        trimmed.parse::<u32>().ok().or(Some(0))
    };
    match port {
        Some(port) if port <= 65535 => {
            if default_port(url.scheme()) != Some(port as u16) {
                let _ = url.set_port(Some(port as u16));
            }
        }
        _ => {
            let _ = url.set_port(None);
        }
    }
}

fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        "ftp" => Some(21),
        _ => None,
    }
}

pub fn url_global(rt: &Rt) -> Value {
    let proto = rt.builtins.url.clone();
    let fp = rt.builtins.function.clone();
    let construct_proto = proto.clone();
    let ctor = constructor(
        &fp,
        &proto,
        "URL",
        1,
        NativeFn {
            call: requires_new("URL"),
            construct: Some(Rc::new(move |rt, _site, args, new_target| {
                if args.is_empty() {
                    return NResult::err(type_error(
                        "new URL(...) requires a URL string and an optional base URL.",
                    ));
                }
                let input = url_argument(&args[0]);
                let base = match arg(&args, 1) {
                    Value::Undefined => None,
                    other => Some(url_argument(&other)),
                };
                match parse_url(&input, base.as_deref()) {
                    Some(parsed) => NResult::ok(Value::Object(make_url(
                        rt,
                        prototype_from(&new_target, &construct_proto),
                        parsed,
                    ))),
                    None => NResult::err(type_error(format!(
                        "new URL(...) received an invalid URL{}.",
                        if base.is_none() { "" } else { " or base URL" }
                    ))),
                }
            })),
            callback: true,
        },
    );
    let parse = |name: &'static str| -> Method {
        method(name, 1, move |rt, _site, _this, args| {
            if args.is_empty() {
                return NResult::err(type_error(format!("URL.{name} requires a URL argument.")));
            }
            let input = url_argument(&args[0]);
            let base = match arg(&args, 1) {
                Value::Undefined => None,
                other => Some(url_argument(&other)),
            };
            match parse_url(&input, base.as_deref()) {
                Some(parsed) => {
                    if name == "canParse" {
                        NResult::ok(true)
                    } else {
                        NResult::ok(Value::Object(make_url(rt, rt.builtins.url.clone(), parsed)))
                    }
                }
                None => NResult::ok(if name == "canParse" {
                    Value::Bool(false)
                } else {
                    Value::Null
                }),
            }
        })
    };
    methods(&fp, &ctor, vec![parse("canParse"), parse("parse")]);

    for name in URL_PROPERTIES {
        let getter: Getter = Rc::new(move |this| {
            let o = url_receiver(this, name)?;
            Ok(Value::from(with_url(&o, |u| {
                read_property(&u.url.borrow(), name)
            })))
        });
        let setter: Option<Setter> = if name == "origin" {
            None
        } else {
            Some(Rc::new(move |this, value| {
                let o = url_receiver(this, name)?;
                let text = coerce_to_string(&value).to_rust();
                with_url(&o, |u| {
                    let result = write_property(&mut u.url.borrow_mut(), name, &text);
                    if result.is_err() {
                        return Err(type_error(format!("URL.{name} received an invalid value.")));
                    }
                    if name == "href" || name == "search" {
                        u.params.reparse(&u.url.borrow());
                    }
                    Ok(())
                })
            }))
        };
        define_accessor(&proto, name, Some(getter), setter);
    }
    let search_params: Getter = Rc::new(|this| {
        let o = url_receiver(this, "searchParams")?;
        Ok(with_url(&o, |u| {
            u.params_obj
                .borrow()
                .clone()
                .map(Value::Object)
                .unwrap_or_default()
        }))
    });
    define_accessor(&proto, "searchParams", Some(search_params), None);
    methods(
        &fp,
        &proto,
        vec![
            method("toString", 0, |_, _, this, _| {
                NResult::from(
                    url_receiver(&this, "toString")
                        .map(|o| Value::from(with_url(&o, |u| u.href()))),
                )
            }),
            method("toJSON", 0, |_, _, this, _| {
                NResult::from(
                    url_receiver(&this, "toJSON").map(|o| Value::from(with_url(&o, |u| u.href()))),
                )
            }),
        ],
    );
    Value::Object(ctor)
}
