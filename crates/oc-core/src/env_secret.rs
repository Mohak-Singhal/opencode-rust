//! Write-only environment secrets (`core/src/env-secret.ts`, 2.5.1): stored
//! name/value pairs injected into shell tool environments, with values
//! scrubbed from tool output. List/remove never expose values.

use std::collections::BTreeMap;

use oc_storage::Database;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

/// Write-only metadata view of a stored secret (`EnvSecret.Summary`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    pub id: String,
    pub name: String,
    pub scope: String,
    #[serde(rename = "projectID", default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(rename = "timeCreated")]
    pub time_created: i64,
    #[serde(rename = "timeUpdated")]
    pub time_updated: i64,
}

/// A set/remove validation failure (`EnvSecret.InvalidError`): the HTTP layer
/// maps it to `InvalidRequestError{kind: "env_secret_invalid", field?}`.
#[derive(Debug, Clone, PartialEq)]
pub struct SecretError {
    pub field: Option<String>,
    pub message: String,
}

impl SecretError {
    fn invalid(field: &str, message: impl Into<String>) -> Self {
        Self {
            field: Some(field.to_string()),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for SecretError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SecretError {}

const RESERVED_NAMES: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "SHELL",
    "IFS",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_LIBRARY_PATH",
    "NODE_OPTIONS",
    "BUN_OPTIONS",
    "OPENCODE_SESSION_ID",
    "OPENCODE_PASSWORD",
    "OPENCODE_FLAGS",
    "OPENCODE_CONFIG",
];

fn scope_key(scope: &str, project_id: Option<&str>) -> String {
    if scope == "global" {
        "global".to_string()
    } else {
        format!(
            "project:{project_id}",
            project_id = project_id.unwrap_or_default()
        )
    }
}

fn validate_scope(scope: &str, project_id: Option<&str>) -> Result<(), SecretError> {
    if scope == "project" && project_id.is_none() {
        return Err(SecretError::invalid(
            "projectID",
            "projectID is required for project-scoped secrets",
        ));
    }
    if scope == "global" && project_id.is_some() {
        return Err(SecretError::invalid(
            "projectID",
            "projectID must be omitted for global secrets",
        ));
    }
    Ok(())
}

fn row_summary(row: &rusqlite::Row) -> rusqlite::Result<Summary> {
    Ok(Summary {
        id: row.get(0)?,
        name: row.get(1)?,
        scope: row.get(2)?,
        project_id: row.get(3)?,
        time_created: row.get(4)?,
        time_updated: row.get(5)?,
    })
}

const SUMMARY_COLUMNS: &str = "id, name, scope, project_id, time_created, time_updated";

/// Stored secret metadata matching the list filters (`EnvSecret.list`).
pub fn list(
    db: &Database,
    scope: Option<&str>,
    project_id: Option<&str>,
) -> anyhow::Result<Vec<Summary>> {
    let pid_text = |pid: &str| vec![rusqlite::types::Value::Text(pid.to_string())];
    let (cond, args): (String, Vec<rusqlite::types::Value>) = if scope == Some("global") {
        ("scope = 'global'".to_string(), vec![])
    } else if scope == Some("project") {
        match project_id {
            Some(pid) => (
                "scope = 'project' AND project_id = ?1".to_string(),
                pid_text(pid),
            ),
            None => ("scope = 'project'".to_string(), vec![]),
        }
    } else if let Some(pid) = project_id {
        (
            "(scope = 'global' AND project_id IS NULL) OR (scope = 'project' AND project_id = ?1)"
                .to_string(),
            pid_text(pid),
        )
    } else {
        ("1=1".to_string(), vec![])
    };
    let sql = format!(
        "SELECT {SUMMARY_COLUMNS} FROM env_secret WHERE {cond} \
         ORDER BY name ASC, scope ASC, time_created ASC"
    );
    db.with(|c| {
        let mut stmt = c.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), row_summary)?;
        rows.collect::<Result<Vec<_>, _>>()
    })
}

/// Creates or rotates a secret. Returns the summary and the previous value
/// when a rotation replaced one (for redactor retirement).
pub fn set(
    db: &Database,
    name: &str,
    value: &str,
    scope: &str,
    project_id: Option<&str>,
) -> Result<(Summary, Option<String>), SecretError> {
    validate_scope(scope, project_id)?;
    if RESERVED_NAMES.contains(&name) {
        return Err(SecretError::invalid(
            "name",
            format!("Environment variable name is reserved: {name}"),
        ));
    }
    if value.is_empty() || value.contains('\0') {
        return Err(SecretError::invalid("value", "Secret value is invalid"));
    }
    let key = scope_key(scope, project_id);
    let now = oc_storage::db::now_ms();
    db.immediate(|c| {
        if scope == "project" {
            let pid = project_id.expect("validate_scope");
            let exists: Option<String> = c
                .query_row("SELECT id FROM project WHERE id = ?1", params![pid], |r| {
                    r.get(0)
                })
                .optional()?;
            if exists.is_none() {
                return Err(SecretError::invalid(
                    "projectID",
                    format!("Unknown project: {pid}"),
                )
                .into());
            }
        }
        let previous: Option<String> = c
            .query_row(
                "SELECT value FROM env_secret WHERE scope_key = ?1 AND name = ?2",
                params![key, name],
                |r| r.get(0),
            )
            .optional()?;
        let stored_project: Option<String> = if scope == "project" {
            project_id.map(str::to_string)
        } else {
            None
        };
        let summary = c.query_row(
            "INSERT INTO env_secret (id, name, scope, scope_key, project_id, value, time_created, time_updated) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7) \
             ON CONFLICT(scope_key, name) DO UPDATE SET value = excluded.value, time_updated = excluded.time_updated \
             RETURNING id, name, scope, project_id, time_created, time_updated",
            params![
                oc_schema::id::ascending("sec"),
                name,
                scope,
                key,
                stored_project,
                value,
                now
            ],
            row_summary,
        )?;
        Ok((summary, previous.filter(|p| p != value)))
    })
    .map_err(|e: anyhow::Error| match e.downcast::<SecretError>() {
        Ok(secret) => secret,
        Err(other) => SecretError {
            field: None,
            message: other.to_string(),
        },
    })
}

/// Removes a secret if present. Returns its scope/project/value for redactor
/// retirement when a row was deleted.
pub fn remove(
    db: &Database,
    name: &str,
    scope: &str,
    project_id: Option<&str>,
) -> Result<Option<(String, Option<String>, String)>, SecretError> {
    validate_scope(scope, project_id)?;
    let key = scope_key(scope, project_id);
    db.with(|c| {
        let row: Option<(String, Option<String>, String)> = c
            .query_row(
                "DELETE FROM env_secret WHERE scope_key = ?1 AND name = ?2 \
                 RETURNING scope, project_id, value",
                params![key, name],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        Ok(row)
    })
    .map_err(|e| SecretError {
        field: None,
        message: e.to_string(),
    })
}

/// Effective secrets for a project: globals overlaid by project values
/// (`EnvSecret.resolve`, internal-only shell injection).
pub fn resolve(db: &Database, project_id: &str) -> anyhow::Result<BTreeMap<String, String>> {
    db.with(|c| {
        let mut stmt = c.prepare(
            "SELECT name, scope, value FROM env_secret WHERE \
             (scope = 'global' AND project_id IS NULL) OR (scope = 'project' AND project_id = ?1)",
        )?;
        let rows = stmt.query_map(params![project_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        let mut globals = BTreeMap::new();
        let mut projects = BTreeMap::new();
        for row in rows {
            let (name, scope, value) = row?;
            if scope == "global" {
                globals.insert(name, value);
            } else {
                projects.insert(name, value);
            }
        }
        globals.extend(projects);
        Ok(globals)
    })
}

const MIN_SECRET_LENGTH: usize = 6;

/// Scrubber for secret values and their encoded variants in tool output
/// (`EnvSecretRedact.create`).
#[derive(Debug, Clone)]
pub struct Redactor {
    needles: Vec<(String, String)>,
    max_needle_length: usize,
}

impl Default for Redactor {
    fn default() -> Self {
        Self {
            needles: Vec::new(),
            max_needle_length: 0,
        }
    }
}

fn variants(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |candidate: String| {
        if candidate.chars().count() >= MIN_SECRET_LENGTH && !out.contains(&candidate) {
            out.push(candidate);
        }
    };
    add(raw.to_string());
    let trimmed = raw.trim();
    if trimmed != raw {
        add(trimmed.to_string());
    }
    let std_b64 =
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, raw.as_bytes());
    add(std_b64.clone());
    add(to_base64url(raw.as_bytes()));
    add(base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        format!("{raw}\n").as_bytes(),
    ));
    let json_escaped = serde_json::to_string(raw)
        .unwrap_or_default()
        .trim_matches('"')
        .to_string();
    if json_escaped != raw {
        add(json_escaped);
    }
    let encoded = encode_uri_component(raw);
    if encoded != raw {
        add(encoded.clone());
        let lower_hex = lower_hex_escapes(&encoded);
        if lower_hex != encoded {
            add(lower_hex);
        }
    }
    out
}

fn to_base64url(bytes: &[u8]) -> String {
    base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, bytes)
}

/// JS `encodeURIComponent`: percent-encode all but `A-Za-z0-9-_.!~*'()`.
fn encode_uri_component(raw: &str) -> String {
    let mut out = String::new();
    for byte in raw.bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if keep {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn lower_hex_escapes(encoded: &str) -> String {
    let bytes = encoded.as_bytes();
    let mut out = String::with_capacity(encoded.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && bytes[i + 1].is_ascii_hexdigit()
            && bytes[i + 2].is_ascii_hexdigit()
        {
            out.push('%');
            out.push((bytes[i + 1] as char).to_ascii_lowercase());
            out.push((bytes[i + 2] as char).to_ascii_lowercase());
            i += 3;
        } else {
            // Percent escapes are ASCII-aligned; non-ASCII was encoded above,
            // so byte-wise copying stays on char boundaries for the rest.
            let ch_len = utf8_len(bytes[i]);
            out.push_str(&encoded[i..i + ch_len]);
            i += ch_len;
        }
    }
    out
}

fn utf8_len(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first >= 0xF0 {
        4
    } else if first >= 0xE0 {
        3
    } else {
        2
    }
}

impl Redactor {
    /// Builds a redactor from active secrets plus retired (rotated/removed)
    /// values retained for scrubbing older output.
    pub fn create(active: &BTreeMap<String, String>, retired: &[(String, String)]) -> Redactor {
        let mut needles: Vec<(String, String)> = Vec::new();
        let mut register = |name: &str, raw: &str| {
            let replacement = format!("[REDACTED:{name}]");
            for candidate in variants(raw) {
                if !needles.iter().any(|(n, _)| n == &candidate) {
                    needles.push((candidate, replacement.clone()));
                }
            }
        };
        for (name, raw) in active {
            register(name, raw);
        }
        for (name, raw) in retired {
            register(name, raw);
        }
        needles.sort_by(|a, b| b.0.chars().count().cmp(&a.0.chars().count()));
        let max_needle_length = needles.first().map(|(n, _)| n.chars().count()).unwrap_or(0);
        Redactor {
            needles,
            max_needle_length,
        }
    }

    pub fn active(&self) -> bool {
        !self.needles.is_empty()
    }

    pub fn max_needle_length(&self) -> usize {
        self.max_needle_length
    }

    /// Longest needle matching at `chars[pos..]`, if any.
    fn match_at(&self, chars: &[char], pos: usize) -> Option<(&str, &str)> {
        for (needle, replacement) in &self.needles {
            let nchars: Vec<char> = needle.chars().collect();
            if chars[pos..].starts_with(&nchars) {
                return Some((needle, replacement));
            }
        }
        None
    }

    pub fn text(&self, input: &str) -> String {
        if !self.active() || input.chars().count() < MIN_SECRET_LENGTH {
            return input.to_string();
        }
        let chars: Vec<char> = input.chars().collect();
        let mut out = String::with_capacity(input.len());
        let mut i = 0;
        while i < chars.len() {
            match self.match_at(&chars, i) {
                Some((needle, replacement)) => {
                    out.push_str(replacement);
                    i += needle.chars().count();
                }
                None => {
                    out.push(chars[i]);
                    i += 1;
                }
            }
        }
        out
    }

    /// Scrubs `body` using prefix/suffix context so secrets straddling chunk
    /// boundaries are still redacted (see upstream `window`).
    pub fn window(&self, prefix: &str, body: &str, suffix: &str, emit_leading: bool) -> String {
        if body.is_empty() || !self.active() {
            return body.to_string();
        }
        let full: Vec<char> = format!("{prefix}{body}{suffix}").chars().collect();
        if full.len() < MIN_SECRET_LENGTH {
            return body.to_string();
        }
        let body_start = prefix.chars().count();
        let body_end = body_start + body.chars().count();
        let mut out = String::new();
        let mut cursor = body_start;
        let mut i = 0;
        while i < full.len() {
            match self.match_at(&full, i) {
                Some((needle, replacement)) => {
                    let start = i;
                    let end = start + needle.chars().count();
                    if end > body_start && start < body_end {
                        let clamped_start = start.max(cursor);
                        if clamped_start > cursor {
                            out.extend(&full[cursor..clamped_start]);
                        }
                        if start >= body_start || emit_leading {
                            out.push_str(replacement);
                        }
                        cursor = cursor.max(end.min(body_end));
                    }
                    i = end;
                }
                None => i += 1,
            }
        }
        if cursor < body_end {
            out.extend(&full[cursor..body_end]);
        }
        out
    }

    /// Scrubs every string (keys included) in a JSON value.
    pub fn value(&self, input: &serde_json::Value) -> serde_json::Value {
        if !self.active() {
            return input.clone();
        }
        match input {
            serde_json::Value::String(s) => serde_json::Value::String(self.text(s)),
            serde_json::Value::Array(items) => {
                serde_json::Value::Array(items.iter().map(|v| self.value(v)).collect())
            }
            serde_json::Value::Object(map) => {
                let mut out = serde_json::Map::new();
                for (k, v) in map {
                    out.insert(self.text(k), self.value(v));
                }
                serde_json::Value::Object(out)
            }
            other => other.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_list_resolve_remove_roundtrip() {
        let db = Database::memory().unwrap();
        let (summary, previous) = set(&db, "MY_KEY", "hunter2-value", "global", None).unwrap();
        assert_eq!(summary.name, "MY_KEY");
        assert_eq!(summary.scope, "global");
        assert!(previous.is_none());
        let listed = list(&db, None, None).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, summary.id);
        // Rotation reports the previous value and keeps id/time_created.
        let (rotated, previous) = set(&db, "MY_KEY", "rotated-value", "global", None).unwrap();
        assert_eq!(previous.as_deref(), Some("hunter2-value"));
        assert_eq!(rotated.id, summary.id);
        assert_eq!(rotated.time_created, summary.time_created);
        let resolved = resolve(&db, "prj_x").unwrap();
        assert_eq!(resolved["MY_KEY"], "rotated-value");
        let removed = remove(&db, "MY_KEY", "global", None).unwrap();
        assert_eq!(removed.unwrap().2, "rotated-value");
        assert!(list(&db, None, None).unwrap().is_empty());
    }

    #[test]
    fn validation_rejects_reserved_and_bad_scope() {
        let db = Database::memory().unwrap();
        let err = set(&db, "PATH", "x", "global", None).unwrap_err();
        assert_eq!(err.field.as_deref(), Some("name"));
        let err = set(&db, "OK_NAME", "x", "project", None).unwrap_err();
        assert_eq!(err.field.as_deref(), Some("projectID"));
        let err = set(&db, "OK_NAME", "x", "global", Some("prj_1")).unwrap_err();
        assert_eq!(err.field.as_deref(), Some("projectID"));
        let err = set(&db, "OK_NAME", "", "global", None).unwrap_err();
        assert_eq!(err.field.as_deref(), Some("value"));
    }

    #[test]
    fn redactor_scrubs_raw_and_encoded_variants() {
        let mut active = BTreeMap::new();
        active.insert("MY_KEY".to_string(), "s3cr3t-value".to_string());
        let redactor = Redactor::create(&active, &[]);
        assert!(redactor.active());
        assert_eq!(
            redactor.text("leaked s3cr3t-value here"),
            "leaked [REDACTED:MY_KEY] here"
        );
        let b64 = "czNjcjN0LXZhbHVl";
        assert_eq!(
            redactor.text(&format!("encoded {b64} done")),
            "encoded [REDACTED:MY_KEY] done"
        );
        // Short inputs pass through untouched.
        assert_eq!(redactor.text("tiny"), "tiny");
        // Window redaction across a chunk boundary.
        let scrubbed = redactor.window("prefix s3cr3t-", "value suffix", "", true);
        assert_eq!(scrubbed, "[REDACTED:MY_KEY] suffix");
    }
}

impl crate::app::App {
    /// Retains a rotated/removed secret value for scrubbing older output and
    /// invalidates the affected redactor caches (upstream `rememberRetired` +
    /// `invalidate`): a global change clears every project's cache.
    pub fn record_env_secret_retired(
        &self,
        scope: &str,
        project_id: Option<&str>,
        name: &str,
        value: &str,
    ) {
        let key = scope_key(scope, project_id);
        {
            let mut retired = self.env_secret_retired.lock();
            let entries = retired.entry(key.clone()).or_default();
            if !entries.iter().any(|(n, v)| n == name && v == value) {
                entries.push((name.to_string(), value.to_string()));
            }
        }
        let mut cache = self.env_secret_redactors.lock();
        if scope == "global" {
            cache.clear();
        } else if let Some(pid) = project_id {
            cache.remove(pid);
        }
    }

    /// The cached redactor for a project: active secrets plus everything
    /// retired during this process's lifetime (upstream `EnvSecret.redactor`).
    pub fn env_secret_redactor(
        &self,
        project_id: &str,
    ) -> Result<std::sync::Arc<Redactor>, String> {
        if let Some(cached) = self.env_secret_redactors.lock().get(project_id) {
            return Ok(cached.clone());
        }
        let active = resolve(&self.db, project_id).map_err(|e| e.to_string())?;
        let project_key = scope_key("project", Some(project_id));
        let retired = self.env_secret_retired.lock();
        let mut previous: Vec<(String, String)> = Vec::new();
        if let Some(global) = retired.get("global") {
            previous.extend(global.iter().cloned());
        }
        if let Some(project) = retired.get(&project_key) {
            previous.extend(project.iter().cloned());
        }
        drop(retired);
        let built = std::sync::Arc::new(Redactor::create(&active, &previous));
        self.env_secret_redactors
            .lock()
            .insert(project_id.to_string(), built.clone());
        Ok(built)
    }
}
