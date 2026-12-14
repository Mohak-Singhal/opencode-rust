//! The experimental `path` global (core's `codemode/path.ts`, upstream 2.3.1 #64476, on only with `full_codemode`):
//! Node's `path` module as Bun 1.4 gives it, with `path.posix` and `path.win32`, where `resolve` and `relative` start
//! from the session's directory instead of the server's working directory.
//!
//! Upstream hands the program the host's own module, so this is a port of Node's `lib/path.js` (both flavours, on
//! UTF-16 code units like the original) with Bun's argument checks and error texts, and of Bun's glob matching for
//! `matchesGlob` (see [`crate::glob`]). Only functions and separators cross: `posix` and `win32` point back at their
//! module, which a global can't hold, so each becomes a copy of its own functions. The host's flavour (POSIX, or
//! Win32 on Windows) resolves from the session's directory; the other can't read that directory as absolute
//! (`C:\proj` isn't a POSIX path), so it resolves from its own root (`/` or `\`).

use std::sync::Arc;

use crate::host::{Extension, GlobalsExtension, HostCall, HostFn, HostValue};

mod module;
mod posix;
mod values;
mod win32;

use posix::{
    basename, extname, normalize_string, posix_dirname, posix_join, posix_normalize, posix_parse,
    posix_relative, posix_resolve, slice,
};
use values::{node_string_arg, string_arg, to_js_string, truthy, type_error, type_name};
use win32::{
    win32_dirname, win32_is_absolute, win32_join, win32_normalize, win32_parse, win32_root,
};

/// Which of Node's path implementations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flavour {
    Posix,
    Win32,
}

impl Flavour {
    /// The flavour Node gives as `path` on this platform: Win32 on Windows, POSIX elsewhere.
    pub fn host() -> Flavour {
        if cfg!(windows) {
            Flavour::Win32
        } else {
            Flavour::Posix
        }
    }
    pub fn sep(self) -> &'static str {
        match self {
            Flavour::Posix => "/",
            Flavour::Win32 => "\\",
        }
    }
    pub fn delimiter(self) -> &'static str {
        match self {
            Flavour::Posix => ":",
            Flavour::Win32 => ";",
        }
    }
}

/// The `path` extension for a run in `directory` (the session's directory): the host's flavour as `path`, with
/// `path.posix` and `path.win32`.
pub fn extension(directory: impl Into<String>) -> Arc<dyn Extension> {
    extension_for(Flavour::host(), directory)
}

/// The `path` extension as it is on a host whose own flavour is `host` (tests run both on every platform).
pub fn extension_for(host: Flavour, directory: impl Into<String>) -> Arc<dyn Extension> {
    extension_in(host, directory, process_cwd())
}

/// As [`extension_for`], with `cwd` as the server's working directory, which Bun's `win32.resolve` falls back to for
/// a drive-relative path (`D:x`) or, from `win32.toNamespacedPath`, a relative one.
pub fn extension_in(
    host: Flavour,
    directory: impl Into<String>,
    cwd: impl Into<String>,
) -> Arc<dyn Extension> {
    let directory = directory.into();
    let cwd = cwd.into();
    let flavour = |module: Flavour| {
        let base = if module == host {
            directory.clone()
        } else {
            module.sep().to_string()
        };
        flavour_object(
            Module {
                flavour: module,
                cwd: cwd.clone(),
            },
            base,
        )
    };
    let HostValue::Object(mut fields) = flavour(host) else {
        unreachable!()
    };
    fields.push(("posix".into(), flavour(Flavour::Posix)));
    fields.push(("win32".into(), flavour(Flavour::Win32)));
    Arc::new(GlobalsExtension {
        name: "path".into(),
        modules: Vec::new(),
        globals: vec![("path".into(), HostValue::Object(fields))],
    })
}

// The server's working directory, which Bun's `win32.resolve` falls back to.
fn process_cwd() -> String {
    std::env::current_dir()
        .map(|d| d.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "/".into())
}

// One flavour as the program sees it (`flavor` in core's path.ts): Node's own functions, named as Bun binds them,
// with `resolve` and `relative` starting from `base`.
fn flavour_object(module: Module, base: String) -> HostValue {
    let bound = |name: &'static str, length: usize| {
        let module = module.clone();
        HostFn::new(format!("bound {name}"), length, move |args| {
            HostCall::Ready(module.call(name, &args))
        })
        .into_value()
    };
    let resolve = {
        let (module, base) = (module.clone(), base.clone());
        HostFn::new("resolve", 0, move |args| {
            let mut all = vec![HostValue::String(base.clone())];
            all.extend(args);
            HostCall::Ready(module.call("resolve", &all))
        })
        .into_value()
    };
    let relative = {
        let module = module.clone();
        HostFn::new("relative", 2, move |args| {
            let at = |i: usize| args.get(i).cloned().unwrap_or(HostValue::Undefined);
            let from = module.call("resolve", &[HostValue::String(base.clone()), at(0)]);
            let to = from.and_then(|from| {
                Ok((
                    from,
                    module.call("resolve", &[HostValue::String(base.clone()), at(1)])?,
                ))
            });
            HostCall::Ready(to.and_then(|(from, to)| module.call("relative", &[from, to])))
        })
        .into_value()
    };
    HostValue::Object(vec![
        ("resolve".into(), resolve),
        ("normalize".into(), bound("normalize", 1)),
        ("isAbsolute".into(), bound("isAbsolute", 1)),
        ("join".into(), bound("join", 1)),
        ("relative".into(), relative),
        ("toNamespacedPath".into(), bound("toNamespacedPath", 1)),
        ("dirname".into(), bound("dirname", 1)),
        ("basename".into(), bound("basename", 1)),
        ("extname".into(), bound("extname", 1)),
        ("format".into(), bound("format", 1)),
        ("parse".into(), bound("parse", 1)),
        ("sep".into(), HostValue::str(module.flavour.sep())),
        (
            "delimiter".into(),
            HostValue::str(module.flavour.delimiter()),
        ),
        ("_makeLong".into(), bound("toNamespacedPath", 1)),
        ("matchesGlob".into(), bound("matchesGlob", 2)),
    ])
}

/// One flavour of Node's path module, as Bun gives it; `cwd` is the working directory its `win32.resolve` falls
/// back to.
#[derive(Clone, Debug)]
pub struct Module {
    pub flavour: Flavour,
    pub cwd: String,
}

type Units = Vec<u16>;

const SLASH: u16 = b'/' as u16;
const BACKSLASH: u16 = b'\\' as u16;
const DOT: u16 = b'.' as u16;
const COLON: u16 = b':' as u16;
const QUESTION: u16 = b'?' as u16;

fn units(s: &str) -> Units {
    s.encode_utf16().collect()
}

fn text(u: &[u16]) -> String {
    String::from_utf16_lossy(u)
}

fn is_posix_sep(c: u16) -> bool {
    c == SLASH
}

fn is_sep(c: u16) -> bool {
    c == SLASH || c == BACKSLASH
}

fn is_device_root(c: u16) -> bool {
    (b'a' as u16..=b'z' as u16).contains(&c) || (b'A' as u16..=b'Z' as u16).contains(&c)
}

fn at(s: &[u16], i: usize) -> u16 {
    s.get(i).copied().unwrap_or(0)
}

fn last_index_of(s: &[u16], c: u16) -> isize {
    s.iter()
        .rposition(|&x| x == c)
        .map(|i| i as isize)
        .unwrap_or(-1)
}
