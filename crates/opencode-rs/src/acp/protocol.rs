//! ACP protocol parsing, catalog selection, and tool/content conversion.

use std::collections::HashMap;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::{oneshot, watch};

use super::{AcpError, DIRECTORIES_KEY};
use crate::client::ClientError;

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
                let (p, i) = prefix
                    .split_once('/')
                    .expect("prefix was split on '/' above");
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
