//! `Bun.Glob`: pattern matching and directory scanning.

use std::fs;
use std::path::Path;

use oc_codemode::host::{HostCall, HostFn, HostValue};
use oc_tools::file_access::Kind;
use oc_tools::{ToolContext, file_access};

use super::{async_function, error, function, io_node_error, permission_error, supports};

pub(super) fn glob_value(ctx: ToolContext, pattern: String) -> HostValue {
    let for_match = pattern.clone();
    let scan_ctx = ctx.clone();
    let scan_pattern = pattern.clone();
    let scan = async_function("Bun.Glob.scan", 1, move |args| {
        let ctx = scan_ctx.clone();
        let pattern = scan_pattern.clone();
        Box::pin(async move { scan_glob(&ctx, &pattern, args.first()).await })
    });
    let scan_ctx = ctx;
    let scan_pattern = pattern;
    let scan_sync = HostFn::new("Bun.Glob.scanSync", 1, move |args| {
        let ctx = scan_ctx.clone();
        let pattern = scan_pattern.clone();
        HostCall::Block(Box::pin(async move {
            scan_glob(&ctx, &pattern, args.first()).await
        }))
    })
    .into_value();
    HostValue::Object(vec![
        ("scan".into(), scan),
        ("scanSync".into(), scan_sync),
        (
            "match".into(),
            function("Bun.Glob.match", 1, move |args| {
                let name = match args.first() {
                    Some(HostValue::String(s)) => s,
                    _ => {
                        return HostCall::Ready(Err(HostValue::error(
                            "TypeError",
                            "Bun.Glob.match expects a string.",
                        )));
                    }
                };
                HostCall::Ready(Ok(HostValue::Bool(oc_codemode::glob::matches(
                    &for_match, name,
                ))))
            }),
        ),
    ])
}

pub(super) fn has_glob_magic(segment: &str) -> bool {
    segment.chars().any(|c| {
        matches!(
            c,
            '*' | '?' | '[' | ']' | '{' | '}' | '(' | ')' | '!' | '+' | '@'
        )
    })
}

pub(super) fn names_hidden(segment: &str) -> bool {
    segment.starts_with('.')
        || segment.contains("{.")
        || segment.contains("(.")
        || segment.contains(",.")
        || segment.contains("|.")
}

/// The options of a `Bun.Glob` scan.
struct ScanOptions {
    cwd: String,
    dot: bool,
    absolute: bool,
    only_files: bool,
}

pub(super) async fn scan_glob(
    ctx: &ToolContext,
    given: &str,
    input: Option<&HostValue>,
) -> Result<HostValue, HostValue> {
    let ScanOptions {
        cwd,
        dot,
        absolute,
        only_files,
    } = parse_scan_options(input)?;

    let mut pattern = given;
    while let Some(rest) = pattern.strip_prefix("./") {
        pattern = rest;
    }
    let is_abs_pattern = Path::new(pattern).is_absolute();
    let segments: Vec<&str> = pattern.split('/').collect();
    let wild = segments.iter().position(|s| has_glob_magic(s));
    let fixed = fixed_prefix(pattern, &segments, wild, is_abs_pattern);
    let base = if is_abs_pattern {
        fixed.clone()
    } else if fixed == "." {
        cwd.clone()
    } else {
        Path::new(&cwd).join(&fixed).to_string_lossy().into_owned()
    };

    let target = file_access::resolve(ctx, &base, Some(Kind::Directory));
    file_access::authorize_external(ctx, &[&target], None)
        .await
        .map_err(permission_error)?;
    ctx.host
        .ask_permission(ctx.permission(
            "read",
            vec![target.resource.clone()],
            Some(vec!["*".into()]),
            None,
        ))
        .await
        .map_err(permission_error)?;

    let Some(wild_idx) = wild else {
        return Ok(scan_literal(
            ctx, pattern, &target, &cwd, absolute, only_files,
        ));
    };
    let max_depth = if pattern.contains("**") {
        usize::MAX
    } else {
        segments.len().saturating_sub(wild_idx)
    };
    let hidden = dot || segments[wild_idx..].iter().any(|s| names_hidden(s));

    let prefix_display = if is_abs_pattern {
        fixed.clone()
    } else if fixed == "." {
        String::new()
    } else {
        fixed.clone()
    };
    let cwd_target = if absolute {
        Some(file_access::resolve(ctx, &cwd, Some(Kind::Directory)))
    } else {
        None
    };

    let mut out = Vec::new();
    match fs::read_dir(&target.absolute) {
        Ok(_) => {
            walk_glob(
                &target.absolute,
                Path::new(""),
                max_depth,
                hidden,
                &mut |rel, kind| {
                    let is_file = kind.is_file();
                    let rel_s = rel.to_string_lossy().replace('\\', "/");
                    let candidate = if prefix_display.is_empty() {
                        rel_s
                    } else if prefix_display == "/" {
                        format!("/{rel_s}")
                    } else {
                        format!("{prefix_display}/{rel_s}")
                    };
                    if (!only_files || is_file) && glob_matches_with_dot(pattern, &candidate, dot) {
                        let rendered = if let Some(cwd_t) = &cwd_target {
                            if is_abs_pattern {
                                candidate
                            } else {
                                cwd_t
                                    .absolute
                                    .join(&candidate)
                                    .to_string_lossy()
                                    .into_owned()
                            }
                        } else {
                            candidate
                        };
                        out.push(rendered);
                        if out.len() >= 20_000 {
                            return Err(error("Bun.Glob result limit exceeded"));
                        }
                    }
                    Ok(())
                },
            )?;
        }
        Err(e) if wild_idx > 0 => {
            // Fixed path prefix that does not exist / isn't a directory matches nothing.
            let _ = e;
        }
        Err(e) => {
            return Err(io_node_error(&e, "scandir", &cwd));
        }
    }
    Ok(HostValue::Array(
        out.into_iter().map(HostValue::String).collect(),
    ))
}

/// Reads the scan's cwd string or options object, rejecting anything `Bun.Glob.scan` does not support.
fn parse_scan_options(input: Option<&HostValue>) -> Result<ScanOptions, HostValue> {
    if let Some(HostValue::Object(_)) = input {
        supports(
            "A Bun.Glob scan",
            input,
            &["cwd", "dot", "absolute", "onlyFiles"],
        )?;
    }
    let mut options = ScanOptions {
        cwd: ".".to_string(),
        dot: false,
        absolute: false,
        only_files: true,
    };
    match input {
        Some(HostValue::String(s)) => options.cwd = s.clone(),
        Some(HostValue::Object(entries)) => {
            for (key, value) in entries {
                match (key.as_str(), value) {
                    ("cwd", HostValue::String(v)) => options.cwd = v.clone(),
                    ("dot", HostValue::Bool(v)) => options.dot = *v,
                    ("absolute", HostValue::Bool(v)) => options.absolute = *v,
                    ("onlyFiles", HostValue::Bool(v)) => options.only_files = *v,
                    ("cwd" | "dot" | "absolute" | "onlyFiles", HostValue::Undefined) => {}
                    (name, _) => {
                        return Err(HostValue::error(
                            "TypeError",
                            format!("Invalid value for Bun.Glob.scan option: {name}"),
                        ));
                    }
                }
            }
        }
        Some(HostValue::Undefined) | None => {}
        _ => {
            return Err(HostValue::error(
                "TypeError",
                "Bun.Glob.scan expects a cwd string or options object.",
            ));
        }
    }
    Ok(options)
}

/// The literal directory prefix of the pattern, before its first wildcard segment.
fn fixed_prefix(
    pattern: &str,
    segments: &[&str],
    wild: Option<usize>,
    is_abs_pattern: bool,
) -> String {
    match wild {
        Some(idx) => {
            let joined = segments[..idx].join("/");
            if joined.is_empty() {
                if is_abs_pattern { "/" } else { "." }.to_string()
            } else {
                joined
            }
        }
        None => {
            if pattern.is_empty() {
                ".".to_string()
            } else {
                pattern.to_string()
            }
        }
    }
}

/// A pattern without wildcards names at most one path: it matches when that path exists.
fn scan_literal(
    ctx: &ToolContext,
    pattern: &str,
    target: &file_access::Target,
    cwd: &str,
    absolute: bool,
    only_files: bool,
) -> HostValue {
    let mut results = Vec::new();
    if let Ok(meta) = fs::symlink_metadata(&target.absolute)
        && (!only_files || meta.is_file())
    {
        if absolute {
            let cwd_target = file_access::resolve(ctx, cwd, Some(Kind::Directory));
            results.push(
                cwd_target
                    .absolute
                    .join(pattern)
                    .to_string_lossy()
                    .into_owned(),
            );
        } else {
            results.push(pattern.to_string());
        }
    }
    HostValue::Array(results.into_iter().map(HostValue::String).collect())
}

pub(super) fn glob_matches_with_dot(pattern: &str, path: &str, dot: bool) -> bool {
    if !oc_codemode::glob::matches(pattern, path) {
        return false;
    }
    if dot {
        return true;
    }
    // Check dot segments unless the pattern explicitly matches them.
    let p_segs: Vec<&str> = path.split('/').collect();
    let pat_segs: Vec<&str> = pattern.split('/').collect();
    for (idx, seg) in p_segs.iter().enumerate() {
        if seg.starts_with('.') {
            let explicit = pat_segs.get(idx).is_some_and(|ps| names_hidden(ps))
                || pat_segs
                    .iter()
                    .any(|ps| names_hidden(ps) && pattern.contains("**"));
            if !explicit {
                return false;
            }
        }
    }
    true
}

pub(super) fn walk_glob(
    root: &Path,
    relative: &Path,
    depth: usize,
    hidden: bool,
    visit: &mut impl FnMut(&Path, fs::FileType) -> Result<(), HostValue>,
) -> Result<(), HostValue> {
    if depth == 0 {
        return Ok(());
    }
    let dir = root.join(relative);
    let entries =
        fs::read_dir(&dir).map_err(|e| io_node_error(&e, "scandir", &dir.to_string_lossy()))?;
    for entry in entries {
        let entry = entry.map_err(|e| io_node_error(&e, "scandir", &dir.to_string_lossy()))?;
        let name = entry.file_name();
        let name_s = name.to_string_lossy();
        if !hidden && name_s.starts_with('.') {
            continue;
        }
        let rel = relative.join(name_s.as_ref());
        let kind = entry
            .file_type()
            .map_err(|e| io_node_error(&e, "scandir", &dir.to_string_lossy()))?;
        visit(&rel, kind)?;
        // Follow real directories only (not symlinks), stopping when depth reaches 1.
        if depth > 1 && kind.is_dir() {
            walk_glob(root, &rel, depth - 1, hidden, visit)?;
        }
    }
    Ok(())
}
