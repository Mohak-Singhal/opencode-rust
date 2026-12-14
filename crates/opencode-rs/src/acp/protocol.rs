//! ACP protocol parsing, catalog selection, and tool/content conversion.

use super::*;

/// `ACPClient.classify`
pub(super) fn classify(e: ClientError) -> AcpError {
    if e.is_transport()
        || matches!(
            &e,
            ClientError::Client {
                reason: "MalformedResponse",
                ..
            }
        )
    {
        return AcpError::server_unavailable();
    }
    let body = e.body().cloned().unwrap_or(Value::Null);
    match e.tag() {
        Some("SessionNotFoundError") => {
            AcpError::session_not_found(body.get("sessionID").and_then(Value::as_str).unwrap_or(""))
        }
        Some("InvalidRequestError") => AcpError::invalid_request(
            body.get("message").and_then(Value::as_str).unwrap_or(""),
            body.get("field").and_then(Value::as_str),
        ),
        Some("InvalidCursorError") => AcpError::invalid_request(
            body.get("message").and_then(Value::as_str).unwrap_or(""),
            Some("cursor"),
        ),
        _ => AcpError::defect(),
    }
}

pub(super) type R<T> = Result<T, AcpError>;

pub(super) fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

// ---------------------------------------------------------------------------------------------
// connection

pub(super) struct Conn {
    pub(super) out: Mutex<std::io::Stdout>,
    pub(super) next_id: AtomicI64,
    pub(super) pending: Mutex<HashMap<i64, oneshot::Sender<Result<Value, Value>>>>,
}

impl Conn {
    pub(super) fn send(&self, v: &Value) {
        let mut out = self.out.lock();
        let _ = out.write_all(format!("{v}\n").as_bytes());
        let _ = out.flush();
    }
    pub(super) fn notify(&self, method: &str, params: Value) {
        self.send(&json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }
    pub(super) fn update(&self, session: &str, update: Value) {
        self.notify(
            "session/update",
            json!({"sessionId": session, "update": update}),
        );
    }
    pub(super) fn request(
        &self,
        method: &str,
        params: Value,
    ) -> (i64, oneshot::Receiver<Result<Value, Value>>) {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().insert(id, tx);
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        (id, rx)
    }
    pub(super) fn cancel_request(&self, id: i64) {
        self.pending.lock().remove(&id);
        self.notify("$/cancel_request", json!({"requestId": id}));
    }
    pub(super) fn respond(&self, id: &Value, result: R<Value>) {
        match result {
            Ok(v) => self.send(&json!({"jsonrpc": "2.0", "id": id, "result": v})),
            Err(e) => self.send(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": e.code, "message": e.message, "data": e.data}})),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// paths & directories (`acp/directories.ts`)

/// `path.resolve(FSUtil.windowsPath(p))` against the process directory.
fn node_resolve(p: &str) -> String {
    let cwd = std::env::current_dir().unwrap_or_default();
    oc_tools::util::resolve(&cwd, &oc_tools::file_access::windows_path(p))
        .display()
        .to_string()
}

/// `FSUtil.resolve`: [`node_resolve`], then the real path when there is one.
pub(super) fn fs_resolve(p: &str) -> String {
    let abs = node_resolve(p);
    oc_util::fs::canonicalize(&abs)
        .map(|c| c.display().to_string())
        .unwrap_or(abs)
}

/// `absolutePath` (`acp/tool.ts`): `path.resolve(cwd, p)` unless `p` is absolute already.
pub(super) fn absolutize(p: &str, cwd: &str) -> String {
    if std::path::Path::new(p).has_root() {
        return p.to_string();
    }
    oc_tools::util::resolve(std::path::Path::new(cwd), p)
        .display()
        .to_string()
}

pub(super) fn parse_cwd(cwd: &Value) -> R<String> {
    let c = cwd.as_str().unwrap_or("");
    if c.is_empty() || !std::path::Path::new(c).has_root() {
        return Err(AcpError::invalid_request(
            &format!("cwd must be an absolute path: {c}"),
            Some("cwd"),
        ));
    }
    Ok(c.to_string())
}

pub(super) fn parse_directories(cwd: &Value, dirs: Option<&Value>) -> R<(String, Vec<String>)> {
    let cwd = parse_cwd(cwd)?;
    let mut out: Vec<String> = vec![];
    for d in dirs.and_then(Value::as_array).cloned().unwrap_or_default() {
        let d = d.as_str().unwrap_or("").to_string();
        if d.is_empty()
            || !std::path::Path::new(&d).has_root()
            || d.contains('*')
            || d.contains('?')
        {
            return Err(AcpError::invalid_params(
                format!(
                    "additional directory must be an absolute path without glob characters: {d}"
                ),
                json!({"additionalDirectory": d}),
            ));
        }
        let n = node_resolve(&d);
        if !out.contains(&n) {
            out.push(n);
        }
    }
    let root = fs_resolve(&cwd);
    out.retain(|d| fs_resolve(d) != root);
    Ok((cwd, out))
}

pub(super) fn directory_rules(dirs: &[String]) -> Vec<Value> {
    let mut rules = vec![];
    for d in dirs {
        let mut paths = vec![d.clone()];
        let real = fs_resolve(d);
        if !paths.contains(&real) {
            paths.push(real);
        }
        for p in paths {
            rules.push(json!({"action": "external_directory", "resource": std::path::Path::new(&p).join("*").display().to_string(), "effect": "allow"}));
        }
    }
    rules
}

pub(super) fn listed_directories(session: &Value) -> Vec<String> {
    session
        .pointer(&format!("/metadata/{}", DIRECTORIES_KEY.replace('/', "~1")))
        .and_then(Value::as_array)
        .filter(|a| a.iter().all(Value::is_string))
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------
// catalog & config options (`acp/catalog.ts`, `acp/config-option.ts`)

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Catalog {
    pub(super) models: Vec<Value>,
    pub(super) default_model: Value,
    pub(super) modes: Vec<Value>,
    pub(super) default_mode: String,
    pub(super) commands: Vec<Value>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Selection {
    pub(super) model: Option<Value>,
    pub(super) mode: Option<String>,
}

pub(super) fn variant_ids(model: &Value) -> Vec<String> {
    model
        .get("variants")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.get("id").and_then(Value::as_str).map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn find_model<'a>(catalog: &'a Catalog, provider: &str, id: &str) -> Option<&'a Value> {
    catalog
        .models
        .iter()
        .find(|m| s(m, "providerID") == provider && s(m, "id") == id)
}

fn select_variant(v: Option<&str>, variants: &[String]) -> String {
    match v {
        None | Some("") | Some("default") => "default".into(),
        Some(v) if variants.iter().any(|x| x == v) => v.into(),
        _ if variants.iter().any(|x| x == "default") => "default".into(),
        _ => variants
            .first()
            .cloned()
            .unwrap_or_else(|| "default".into()),
    }
}

fn effort_name(v: &str) -> String {
    v.split(['_', '-'])
        .map(|p| {
            let mut c = p.chars();
            c.next()
                .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn config_options(catalog: &Catalog, sel: &Selection) -> Value {
    let model = sel
        .model
        .clone()
        .unwrap_or_else(|| catalog.default_model.clone());
    let mut models = catalog.models.clone();
    models.sort_by(|a, b| {
        s(a, "providerID")
            .cmp(s(b, "providerID"))
            .then(crate::term::locale_cmp(s(a, "name"), s(b, "name")))
    });
    let mut options = vec![json!({
        "id": "model", "name": "Model", "category": "model", "type": "select",
        "currentValue": format!("{}/{}", s(&model, "providerID"), s(&model, "id")),
        "options": models.iter().map(|m| json!({"value": format!("{}/{}", s(m, "providerID"), s(m, "id")), "name": format!("{}/{}", s(m, "providerID"), s(m, "name"))})).collect::<Vec<_>>(),
    })];
    if let Some(current) = find_model(catalog, s(&model, "providerID"), s(&model, "id")) {
        let variants = variant_ids(current);
        if !variants.is_empty() {
            let mut values = variants.clone();
            if !values.iter().any(|v| v == "default") {
                values.push("default".into());
            }
            options.push(json!({
                "id": "effort", "name": "Effort", "description": "Available effort levels for this model", "category": "thought_level", "type": "select",
                "currentValue": select_variant(model.get("variant").and_then(Value::as_str), &variants),
                "options": values.iter().map(|v| json!({"value": v, "name": effort_name(v)})).collect::<Vec<_>>(),
            }));
        }
    }
    options.push(json!({
        "id": "mode", "name": "Session Mode", "category": "mode", "type": "select",
        "currentValue": sel.mode.clone().unwrap_or_else(|| catalog.default_mode.clone()),
        "options": catalog.modes.iter().map(|m| {
            let mut o = json!({"value": m.get("id"), "name": m.get("name")});
            if let Some(d) = m.get("description").and_then(Value::as_str).filter(|d| !d.is_empty()) { o["description"] = json!(d); }
            o
        }).collect::<Vec<_>>(),
    }));
    Value::Array(options)
}

pub(super) fn available_commands(catalog: &Catalog) -> Value {
    let mut list: Vec<Value> = catalog.commands.iter().map(|c| json!({"name": c.get("name"), "description": c.get("description").and_then(Value::as_str).unwrap_or("")})).collect();
    list.push(json!({"name": "compact", "description": "Compact the session"}));
    Value::Array(list)
}

pub(super) enum Change {
    Model(Value),
    Mode(String),
}

pub(super) fn resolve_change(
    catalog: &Catalog,
    sel: &Selection,
    config: &str,
    value: &str,
) -> R<Change> {
    let current = sel
        .model
        .clone()
        .unwrap_or_else(|| catalog.default_model.clone());
    match config {
        "model" => {
            let advertised = |p: &str, i: &str| find_model(catalog, p, i).is_some();
            let (provider, id, variant) = if let Some((p, i)) =
                value.split_once('/').filter(|(p, i)| advertised(p, i))
            {
                (p.to_string(), i.to_string(), None)
            } else if let Some((prefix, suffix)) = value.rsplit_once('/').and_then(|(pre, suf)| {
                let (p, i) = pre.split_once('/')?;
                find_model(catalog, p, i)
                    .filter(|m| variant_ids(m).iter().any(|v| v == suf))
                    .map(|_| (pre.to_string(), suf.to_string()))
            }) {
                let (p, i) = prefix.split_once('/').unwrap();
                (p.to_string(), i.to_string(), Some(suffix))
            } else {
                match value.split_once('/') {
                    Some((p, i)) => (p.to_string(), i.to_string(), None),
                    None => (value.to_string(), String::new(), None),
                }
            };
            let model = find_model(catalog, &provider, &id)
                .ok_or_else(|| AcpError::invalid_model(&provider, value))?;
            let variants = variant_ids(model);
            if let Some(v) = &variant
                && !variants.contains(v)
            {
                return Err(AcpError::invalid_effort(v));
            }
            let variant = variant.or_else(|| {
                let cv = current.get("variant").and_then(Value::as_str)?;
                (s(&current, "providerID") == provider
                    && s(&current, "id") == id
                    && (cv == "default" || variants.iter().any(|x| x == cv)))
                .then(|| cv.to_string())
            });
            let mut m = json!({"providerID": provider, "id": id});
            if let Some(v) = variant {
                m["variant"] = json!(v);
            }
            Ok(Change::Model(m))
        }
        "effort" => {
            let model = find_model(catalog, s(&current, "providerID"), s(&current, "id"))
                .ok_or_else(|| AcpError::invalid_effort(value))?;
            if value != "default" && !variant_ids(model).iter().any(|v| v == value) {
                return Err(AcpError::invalid_effort(value));
            }
            let mut m = json!({"providerID": current.get("providerID"), "id": current.get("id")});
            m["variant"] = json!(value);
            Ok(Change::Model(m))
        }
        "mode" => {
            if !catalog.modes.iter().any(|m| s(m, "id") == value) {
                return Err(AcpError::invalid_mode(value));
            }
            Ok(Change::Mode(value.into()))
        }
        other => Err(AcpError::invalid_config(other)),
    }
}

// ---------------------------------------------------------------------------------------------
// tools (`acp/tool.ts`)

pub(super) fn canonical(name: &str) -> String {
    let n = name.to_lowercase();
    crate::run::canonical_tool_name(&n).to_string()
}

fn tool_kind(name: &str) -> &'static str {
    match canonical(name).as_str() {
        "shell" => "execute",
        "webfetch" => "fetch",
        "edit" | "patch" | "write" => "edit",
        "grep"
        | "glob"
        | "context"
        | "context7_resolve_library_id"
        | "context7_get_library_docs" => "search",
        "read" => "read",
        "subagent" => "think",
        _ => "other",
    }
}

/// `patchHunks(input)`: the parsed `patchText`, or nothing when it doesn't parse.
fn patch_hunks(input: &Value) -> Vec<Hunk> {
    let Some(text) = input
        .get("patchText")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
    else {
        return vec![];
    };
    oc_tools::patch::parse(text).unwrap_or_default()
}

pub(super) fn locations(name: &str, input: &Value, cwd: &str) -> Value {
    let str_of = |k: &str| input.get(k).and_then(Value::as_str).map(String::from);
    let values: Vec<String> = match canonical(name).as_str() {
        "shell" => vec![
            str_of("workdir")
                .or_else(|| str_of("cwd"))
                .unwrap_or_else(|| cwd.to_string()),
        ],
        "read" | "edit" | "write" => str_of("path")
            .or_else(|| str_of("filePath"))
            .into_iter()
            .collect(),
        "patch" => patch_hunks(input)
            .into_iter()
            .flat_map(|h| match h {
                Hunk::Update {
                    path, move_path, ..
                } => std::iter::once(path).chain(move_path).collect::<Vec<_>>(),
                h => vec![h.path().to_string()],
            })
            .collect(),
        "external_directory" => str_of("filepath").into_iter().collect(),
        "grep"
        | "glob"
        | "context"
        | "context7_resolve_library_id"
        | "context7_get_library_docs" => str_of("path").into_iter().collect(),
        _ => vec![],
    };
    let mut seen = vec![];
    for v in values.into_iter().filter(|v| !v.is_empty()) {
        let a = absolutize(&v, cwd);
        if !seen.contains(&a) {
            seen.push(a);
        }
    }
    Value::Array(seen.into_iter().map(|p| json!({"path": p})).collect())
}

fn tool_title(name: &str, input: &Value, fallback: Option<&str>) -> String {
    if canonical(name) == "shell" {
        return input
            .get("command")
            .and_then(Value::as_str)
            .or_else(|| input.get("cmd").and_then(Value::as_str))
            .or(fallback)
            .unwrap_or(name)
            .to_string();
    }
    fallback
        .filter(|f| !f.is_empty())
        .unwrap_or(name)
        .to_string()
}

fn raw_input(name: &str, input: &Value, cwd: &str) -> Value {
    if canonical(name) != "shell"
        || input.get("cwd").is_some_and(|v| !v.is_null() && v != "")
        || input
            .get("workdir")
            .is_some_and(|v| !v.is_null() && v != "")
    {
        return input.clone();
    }
    let mut o = input.as_object().cloned().unwrap_or_default();
    o.insert("cwd".into(), json!(cwd));
    Value::Object(o)
}

pub(super) fn pending_tool_call(
    id: &str,
    name: &str,
    input: &Value,
    title: Option<&str>,
    cwd: &str,
) -> Value {
    json!({"toolCallId": id, "name": name, "title": tool_title(name, input, title), "kind": tool_kind(name), "status": "pending", "locations": locations(name, input, cwd), "rawInput": raw_input(name, input, cwd)})
}

pub(super) fn running_update(id: &str, name: &str, input: &Value, cwd: &str) -> Value {
    json!({"toolCallId": id, "status": "in_progress", "kind": tool_kind(name), "title": tool_title(name, input, None), "locations": locations(name, input, cwd), "rawInput": raw_input(name, input, cwd)})
}

fn tool_content(content: &Value) -> Vec<Value> {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^data:([^;,]+)(?:;[^,]*)*;base64,(.*)$").unwrap()
    });
    content
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|p| {
            if s(p, "type") == "text" {
                return Some(json!({"type": "content", "content": {"type": "text", "text": s(p, "text")}}));
            }
            let c = RE.captures(s(p, "uri"))?;
            let mime = c.get(1)?.as_str();
            let data = c.get(2)?.as_str();
            mime.starts_with("image/").then(|| json!({"type": "content", "content": {"type": "image", "mimeType": mime, "data": data}}))
        })
        .collect()
}

pub(super) fn completed_update(
    id: &str,
    name: &str,
    input: &Value,
    content: &Value,
    metadata: Option<&Value>,
    cwd: &str,
) -> Value {
    let normalized = tool_content(content);
    let first_text = content
        .as_array()
        .and_then(|a| a.iter().find(|p| s(p, "type") == "text"))
        .map(|p| s(p, "text").to_string());
    let read = if canonical(name) == "read" {
        first_text
            .as_deref()
            .and_then(crate::run::read_display_text)
    } else {
        None
    };
    let is_image = |p: &Value| p.pointer("/content/type").and_then(Value::as_str) == Some("image");
    let images: Vec<Value> = normalized.iter().filter(|p| is_image(p)).cloned().collect();
    let mut all: Vec<Value> = match read {
        Some(r) => vec![json!({"type": "content", "content": {"type": "text", "text": r}})],
        None => normalized
            .iter()
            .filter(|p| !is_image(p))
            .cloned()
            .collect(),
    };
    all.extend(images);
    let mut raw = Map::new();
    if let Some(m) = metadata {
        raw.insert("metadata".into(), m.clone());
    }
    json!({"toolCallId": id, "status": "completed", "locations": locations(name, input, cwd), "content": all, "rawOutput": raw})
}

pub(super) fn error_update(
    id: &str,
    name: &str,
    input: &Value,
    content: &Value,
    metadata: Option<&Value>,
    error: &str,
    cwd: &str,
) -> Value {
    let mut c = tool_content(content);
    c.push(json!({"type": "content", "content": {"type": "text", "text": error}}));
    let mut raw = Map::new();
    if let Some(m) = metadata {
        raw.insert("metadata".into(), m.clone());
    }
    raw.insert("error".into(), json!(error));
    json!({"toolCallId": id, "status": "failed", "kind": tool_kind(name), "title": tool_title(name, input, None), "locations": locations(name, input, cwd), "rawInput": raw_input(name, input, cwd), "content": c, "rawOutput": raw})
}

// ---------------------------------------------------------------------------------------------
// file diffs (`acp/permission.ts`: `withCompletedDiffs`, `permissionPreviews`)

/// A `{type: "diff", path, oldText, newText}` tool-call content item.
fn diff_item(path: &str, old_text: Option<&str>, new_text: &str) -> Value {
    json!({"type": "diff", "path": path, "oldText": old_text, "newText": new_text})
}

pub(super) struct FileInfo {
    pub(super) file: String,
    pub(super) patch: String,
    pub(super) status: String,
}

/// `Schema.decodeUnknownOption(Schema.Array(FileDiff.Info))(metadata?.files)`: every entry must
/// decode, or there are none.
fn decode_files(metadata: Option<&Value>) -> Vec<FileInfo> {
    let count = |v: Option<&Value>| {
        v.and_then(Value::as_f64)
            .is_some_and(|n| n.is_finite() && n >= 0.0 && n.fract() == 0.0)
    };
    let Some(files) = metadata
        .and_then(|m| m.get("files"))
        .and_then(Value::as_array)
    else {
        return vec![];
    };
    let mut out = Vec::with_capacity(files.len());
    for f in files {
        let (Some(file), Some(patch), Some(status)) = (
            f.get("file").and_then(Value::as_str),
            f.get("patch").and_then(Value::as_str),
            f.get("status").and_then(Value::as_str),
        ) else {
            return vec![];
        };
        if !count(f.get("additions"))
            || !count(f.get("deletions"))
            || !["added", "deleted", "modified"].contains(&status)
        {
            return vec![];
        }
        out.push(FileInfo {
            file: file.into(),
            patch: patch.into(),
            status: status.into(),
        });
    }
    out
}

/// `Bun.file(path).text()`.
fn read_text(path: &str) -> Option<String> {
    std::fs::read(path)
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// `withCompletedDiffs(update, source, cwd)`: appends a diff per changed file in the completed
/// tool's `metadata.files`, rebuilding the old text by reversing the recorded patch against the
/// file as it is now.
pub(super) fn with_completed_diffs(
    mut update: Value,
    tool_name: &str,
    input: &Value,
    metadata: Option<&Value>,
    cwd: &str,
) -> Value {
    if s(&update, "sessionUpdate") != "tool_call_update" {
        return update;
    }
    // A script lists each change it made, some without a diff, and the same file more than once; rebuilding them from
    // the file on disk would show its final text for every change.
    if canonical(tool_name) == "execute" {
        return update;
    }
    let hunks = if canonical(tool_name) == "patch" {
        patch_hunks(input)
    } else {
        vec![]
    };
    let diffs: Vec<Value> = decode_files(metadata)
        .iter()
        .filter_map(|f| completed_diff(f, &hunks, cwd))
        .collect();
    if diffs.is_empty() {
        return update;
    }
    match update.get_mut("content").and_then(Value::as_array_mut) {
        Some(content) => content.extend(diffs),
        None => update["content"] = Value::Array(diffs),
    }
    update
}

fn completed_diff(file: &FileInfo, hunks: &[Hunk], cwd: &str) -> Option<Value> {
    let path = absolutize(&file.file, cwd);
    let new_text = if file.status == "deleted" {
        String::new()
    } else {
        read_text(&path)?
    };
    if file.status == "added" {
        return Some(diff_item(&path, None, &new_text));
    }
    let recorded = jsdiff::parse_patch(&file.patch).ok()?.into_iter().next()?;
    if let Some(old_text) = jsdiff::apply_patch(&new_text, &jsdiff::reverse_patch(&recorded)) {
        return Some(diff_item(&path, Some(&old_text), &new_text));
    }
    // Core trims indentation from patch-tool diffs, so rebuild those from its hunks and keep them if the ranges agree.
    let hunk = hunks.iter().find(|h| matches!(h, Hunk::Update { path: p, move_path, .. } if absolutize(move_path.as_deref().unwrap_or(p), cwd) == path));
    let Some(Hunk::Update {
        path: hunk_path,
        chunks,
        ..
    }) = hunk
    else {
        return None;
    };
    if chunks
        .iter()
        .any(|c| c.old_lines.is_empty() || c.new_lines.is_empty())
    {
        return None;
    }
    let swapped: Vec<_> = chunks
        .iter()
        .map(|c| oc_tools::patch::UpdateFileChunk {
            old_lines: c.new_lines.clone(),
            new_lines: c.old_lines.clone(),
            ..c.clone()
        })
        .collect();
    let rebuilt = oc_tools::patch::derive(hunk_path, &swapped, &new_text)
        .ok()?
        .content;
    let ranges = |h: &[jsdiff::PatchHunk]| {
        h.iter()
            .map(|h| (h.old_start, h.old_lines, h.new_start, h.new_lines))
            .collect::<Vec<_>>()
    };
    (ranges(&jsdiff::structured_patch(&rebuilt, &new_text)) == ranges(&recorded))
        .then(|| diff_item(&path, Some(&rebuilt), &new_text))
}

/// `permissionPreviews(toolName, input, metadata, cwd)`: the diffs a permission request shows.
/// Any failure drops every preview, like upstream's `orElseSucceed`.
pub(super) fn permission_previews(
    tool_name: &str,
    input: &Value,
    metadata: Option<&Value>,
    cwd: &str,
) -> Vec<Value> {
    let previews = if canonical(tool_name) == "patch" {
        patch_previews(input, cwd)
    } else {
        decode_files(metadata)
            .iter()
            .map(|f| {
                let path = absolutize(&f.file, cwd);
                let old_text = if f.status == "added" {
                    None
                } else {
                    Some(read_text(&path)?)
                };
                let new_text =
                    jsdiff::apply_patch_str(old_text.as_deref().unwrap_or(""), &f.patch).ok()?;
                Some(new_text.map(|n| diff_item(&path, old_text.as_deref(), &n)))
            })
            .collect::<Option<Vec<_>>>()
            .map(|v| v.into_iter().flatten().collect())
    };
    previews.unwrap_or_default()
}

// Core trims the patch tool's diffs for display, which breaks `applyPatch`, so its previews come from its own hunks.
fn patch_previews(input: &Value, cwd: &str) -> Option<Vec<Value>> {
    patch_hunks(input)
        .iter()
        .map(|hunk| {
            let path = absolutize(hunk.path(), cwd);
            match hunk {
                Hunk::Add { contents, .. } => {
                    let new_text = if contents.ends_with('\n') || contents.is_empty() {
                        contents.clone()
                    } else {
                        format!("{contents}\n")
                    };
                    Some(diff_item(&path, None, &new_text))
                }
                Hunk::Delete { .. } => Some(diff_item(&path, Some(&read_text(&path)?), "")),
                Hunk::Update {
                    path: rel,
                    move_path,
                    chunks,
                } => {
                    let old_text = read_text(&path)?;
                    let derived = oc_tools::patch::derive(rel, chunks, &old_text).ok()?;
                    let target = move_path
                        .as_deref()
                        .map(|m| absolutize(m, cwd))
                        .unwrap_or(path);
                    Some(diff_item(&target, Some(&old_text), &derived.content))
                }
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// prompt content (`acp/content.ts`, `acp/prompt.ts`)

fn filename_from_uri(uri: &str) -> Option<String> {
    if uri.is_empty() || uri.starts_with("data:") {
        return None;
    }
    let base = |p: &str| {
        p.rsplit('/')
            .next()
            .filter(|b| !b.is_empty())
            .map(String::from)
    };
    match url::Url::parse(uri) {
        Ok(u) => {
            if let Some((_, p)) = u.query_pairs().find(|(k, _)| k == "path") {
                return base(&p);
            }
            base(&percent_encoding::percent_decode_str(u.path()).decode_utf8_lossy())
        }
        Err(_) => base(uri),
    }
}

/// Converted ACP prompt part: `(text, synthetic, ignored)` or a file `(url, filename, mime)`.
#[derive(Debug, Clone)]
pub(super) enum Part {
    Text {
        text: String,
        synthetic: bool,
        ignored: bool,
    },
    File {
        url: String,
        filename: String,
        #[allow(dead_code)]
        mime: String,
    },
}

fn resource_link_to_part(uri: &str, name: Option<&str>, mime: Option<&str>) -> Part {
    let mime = mime.unwrap_or("text/plain").to_string();
    if uri.starts_with("file://") {
        let filename = name
            .filter(|n| !n.is_empty())
            .map(String::from)
            .or_else(|| filename_from_uri(uri))
            .unwrap_or_else(|| "file".into());
        return Part::File {
            url: uri.into(),
            filename,
            mime,
        };
    }
    if uri.starts_with("zed://")
        && let Ok(u) = url::Url::parse(uri)
        && let Some((_, path)) = u.query_pairs().find(|(k, _)| k == "path")
    {
        let file_url = url::Url::from_file_path(path.as_ref())
            .map(|u| u.to_string())
            .unwrap_or_else(|_| format!("file://{path}"));
        let filename = name
            .filter(|n| !n.is_empty())
            .map(String::from)
            .or_else(|| path.rsplit('/').next().map(String::from))
            .unwrap_or_else(|| "file".into());
        return Part::File {
            url: file_url,
            filename,
            mime,
        };
    }
    Part::Text {
        text: match name {
            Some(n) if !n.is_empty() => format!("[{n}]({uri})"),
            _ => uri.to_string(),
        },
        synthetic: false,
        ignored: false,
    }
}

fn prompt_parts(blocks: &[Value]) -> Vec<Part> {
    let mut parts = vec![];
    for b in blocks {
        match s(b, "type") {
            "text" => {
                let audience: Vec<&str> = b
                    .pointer("/annotations/audience")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                parts.push(Part::Text {
                    text: s(b, "text").into(),
                    synthetic: audience == ["assistant"],
                    ignored: audience == ["user"],
                });
            }
            "image" => {
                let data = s(b, "data");
                let uri = s(b, "uri");
                let mime = s(b, "mimeType");
                let url = if !data.is_empty() {
                    format!("data:{mime};base64,{data}")
                } else {
                    uri.to_string()
                };
                if url.is_empty() {
                    continue;
                }
                let filename = filename_from_uri(uri).unwrap_or_else(|| "image".into());
                if url.starts_with("data:") {
                    parts.push(Part::File {
                        url,
                        filename,
                        mime: mime.into(),
                    });
                } else {
                    parts.push(resource_link_to_part(&url, Some(&filename), Some(mime)));
                }
            }
            "resource_link" => parts.push(resource_link_to_part(
                s(b, "uri"),
                b.get("name").and_then(Value::as_str),
                b.get("mimeType").and_then(Value::as_str),
            )),
            "resource" => {
                let r = b.get("resource").cloned().unwrap_or(Value::Null);
                let uri = s(&r, "uri");
                if let Some(text) = r.get("text").and_then(Value::as_str) {
                    let label = match url::Url::parse(uri) {
                        Ok(u) if u.scheme() == "file" => {
                            let path = u
                                .to_file_path()
                                .map(|p| p.display().to_string())
                                .unwrap_or_else(|_| {
                                    percent_encoding::percent_decode_str(u.path())
                                        .decode_utf8_lossy()
                                        .into_owned()
                                });
                            let line =
                                u.fragment()
                                    .and_then(|f| f.strip_prefix('L'))
                                    .and_then(|l| {
                                        let digits: String =
                                            l.chars().take_while(char::is_ascii_digit).collect();
                                        (!digits.is_empty()).then_some(digits)
                                    });
                            format!(
                                "{path}{}",
                                line.map(|l| format!(":{l}")).unwrap_or_default()
                            )
                        }
                        _ => uri.to_string(),
                    };
                    parts.push(Part::Text {
                        text: format!("[{label}]\n{text}"),
                        synthetic: false,
                        ignored: false,
                    });
                } else if let (Some(blob), Some(mime)) = (
                    r.get("blob").and_then(Value::as_str),
                    r.get("mimeType").and_then(Value::as_str),
                ) {
                    let url = if uri.starts_with("data:") {
                        uri.to_string()
                    } else {
                        format!("data:{mime};base64,{blob}")
                    };
                    parts.push(Part::File {
                        url,
                        filename: filename_from_uri(uri).unwrap_or_else(|| "file".into()),
                        mime: mime.into(),
                    });
                }
            }
            _ => {}
        }
    }
    parts
}

pub(super) struct Prepared {
    pub(super) text: String,
    pub(super) files: Vec<Value>,
    pub(super) synthetic: Vec<String>,
    pub(super) slash: Option<(String, String)>,
    pub(super) start_compaction: bool,
    pub(super) start_id: String,
    pub(super) command: Option<Value>,
}

pub(super) fn prepare(catalog: &Catalog, blocks: &[Value]) -> R<Prepared> {
    if blocks
        .iter()
        .any(|b| s(b, "type") == "image" && s(b, "data").is_empty() && s(b, "uri").is_empty())
    {
        return Err(AcpError::invalid_request(
            "image content has no data or uri",
            Some("prompt"),
        ));
    }
    let mut parts = prompt_parts(blocks);
    for p in parts.iter_mut() {
        if let Part::File { url, filename, .. } = p
            && url.starts_with("file://")
        {
            let path = url::Url::parse(url)
                .ok()
                .and_then(|u| u.to_file_path().ok());
            let readable = path
                .as_ref()
                .is_some_and(|p| p.is_dir() || std::fs::File::open(p).is_ok());
            if !readable {
                *p = Part::Text {
                    text: format!("[{filename}]({url})"),
                    synthetic: false,
                    ignored: false,
                };
            }
        }
    }
    let visible: Vec<&Part> = parts
        .iter()
        .filter(|p| {
            !matches!(
                p,
                Part::Text {
                    synthetic: true,
                    ..
                } | Part::Text { ignored: true, .. }
            )
        })
        .collect();
    let text = visible
        .iter()
        .filter_map(|p| {
            if let Part::Text { text, .. } = p {
                Some(text.clone())
            } else {
                None
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let files = visible
        .iter()
        .filter_map(|p| {
            if let Part::File { url, filename, .. } = p {
                Some(json!({"uri": url, "name": filename}))
            } else {
                None
            }
        })
        .collect();
    let synthetic = parts
        .iter()
        .filter_map(|p| {
            if let Part::Text {
                text,
                synthetic: true,
                ..
            } = p
            {
                Some(text.clone())
            } else {
                None
            }
        })
        .collect();
    let trimmed = text.trim();
    let slash = trimmed.strip_prefix('/').and_then(|rest| {
        let mut tokens = rest.split_whitespace();
        let name = tokens.next()?.to_string();
        Some((
            name,
            tokens.collect::<Vec<_>>().join(" ").trim().to_string(),
        ))
    });
    let start_compaction = slash.as_ref().is_some_and(|(n, _)| n == "compact");
    let command = slash
        .as_ref()
        .and_then(|(n, _)| catalog.commands.iter().find(|c| s(c, "name") == n).cloned());
    Ok(Prepared {
        text,
        files,
        synthetic,
        slash,
        start_compaction,
        start_id: oc_schema::id::message(),
        command,
    })
}

/// `partsToContentChunks` for replayed user files.
pub(super) fn file_chunk(url: &str, filename: Option<&str>, mime: &str) -> Option<Value> {
    if url.starts_with("file://") {
        return Some(
            json!({"type": "resource_link", "uri": url, "name": filename.unwrap_or("file"), "mimeType": mime}),
        );
    }
    let re = regex::Regex::new(r"^data:([^;]+);base64,(.*)$").unwrap();
    let c = re.captures(url)?;
    let (m, data) = (c.get(1)?.as_str(), c.get(2)?.as_str());
    let file_url = |n: &str| {
        url::Url::from_file_path(std::env::current_dir().unwrap_or_default().join(n))
            .map(|u| u.to_string())
            .unwrap_or_default()
    };
    if m.starts_with("image/") {
        return Some(
            json!({"type": "image", "mimeType": m, "data": data, "uri": file_url(filename.unwrap_or("image"))}),
        );
    }
    if m.starts_with("text/") || m == "application/json" {
        let text = base64::engine::general_purpose::STANDARD
            .decode(data)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        return Some(
            json!({"type": "resource", "resource": {"uri": file_url(filename.unwrap_or("file")), "mimeType": m, "text": text}}),
        );
    }
    Some(
        json!({"type": "resource", "resource": {"uri": file_url(filename.unwrap_or("file")), "mimeType": m, "blob": data}}),
    )
}

// ---------------------------------------------------------------------------------------------
// capabilities

#[derive(Clone, Copy, Default)]
pub(super) struct Caps {
    pub(super) child_updates: bool,
    pub(super) form_elicitation: bool,
    pub(super) compaction: bool,
}

pub(super) fn parse_caps(c: Option<&Value>) -> Caps {
    let Some(c) = c else { return Caps::default() };
    let present = |p: &str| c.pointer(p).is_some_and(|v| !v.is_null());
    Caps {
        child_updates: c.pointer("/_meta/opencode~1child-session-updates")
            == Some(&Value::Bool(true)),
        form_elicitation: present("/elicitation/form"),
        compaction: present("/session/compaction"),
    }
}

// ---------------------------------------------------------------------------------------------
// agent

pub(super) struct Attached {
    pub(super) cwd: String,
    pub(super) selection: Selection,
    /// The attachment's scope (`sessions.ts` `Entry.scope`): set when the session is detached or attached again,
    /// which stops whatever was forked into it (background following of child sessions).
    pub(super) scope: Arc<watch::Sender<bool>>,
}

pub(super) struct TurnCtl {
    pub(super) cancel: watch::Sender<bool>,
    pub(super) done: watch::Receiver<bool>,
}
