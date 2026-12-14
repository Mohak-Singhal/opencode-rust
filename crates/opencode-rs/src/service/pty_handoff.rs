//! The PTY handoff sidecar (`pty-handoff.ts`): preparing, completing and clearing the persistent
//! PTY handoff between service generations.

use std::path::{Path, PathBuf};

use oc_server::service::{Registration, read_registration};
use serde_json::Value;

use super::PROBE_TIMEOUT;
use super::config::write_private_new;
use super::probe::discover;
use crate::client::{Client, Endpoint, Req};

fn sidecar(file: &Path) -> PathBuf {
    PathBuf::from(format!("{}.pty-handoff", file.display()))
}

#[derive(Debug, Clone)]
struct Sidecar {
    source_id: Option<String>,
    source_pid: u64,
    source_url: String,
    handoff: Value,
    expires_at: f64,
}

fn is_handoff(v: &Value) -> bool {
    v.get("directory").is_some_and(Value::is_string)
        && v.get("instanceID").is_some_and(Value::is_string)
        && v.get("ticket").is_some_and(Value::is_string)
        && v.get("expiresAt")
            .and_then(Value::as_f64)
            .is_some_and(f64::is_finite)
}

fn read_sidecar(file: &Path) -> Option<Sidecar> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(sidecar(file)).ok()?).ok()?;
    let source = v.get("source")?.as_object()?;
    let handoff = v.get("handoff")?.clone();
    if !handoff.is_null() && !is_handoff(&handoff) {
        return None;
    }
    if source.get("id").is_some_and(|i| !i.is_string()) {
        return None;
    }
    Some(Sidecar {
        source_id: source.get("id").and_then(Value::as_str).map(String::from),
        source_pid: source.get("pid")?.as_f64()? as u64,
        source_url: source.get("url")?.as_str()?.to_string(),
        handoff,
        expires_at: v.get("expiresAt")?.as_f64().filter(|f| f.is_finite())?,
    })
}

fn sidecar_same(s: &Sidecar, info: &Registration) -> bool {
    s.source_id == info.id && s.source_pid == info.pid as u64 && s.source_url == info.url
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

pub fn pty_clear(file: &Path) {
    let _ = std::fs::remove_file(sidecar(file));
}

pub(super) fn pty_complete(file: &Path, info: &Registration) {
    if let Some(s) = read_sidecar(file)
        && !sidecar_same(&s, info)
    {
        pty_clear(file);
    }
}

/// `PtyHandoff.environment(file)` → the `OPENCODE_PTY_HANDOFF` value (None removes it).
pub(super) fn pty_environment(file: &Path) -> Option<String> {
    let record = read_sidecar(file)?;
    let current = read_registration(file);
    let valid =
        record.expires_at > now_ms() && current.as_ref().is_none_or(|c| sidecar_same(&record, c));
    if !valid || record.handoff.is_null() {
        return None;
    }
    Some(record.handoff.to_string())
}

pub(super) async fn pty_prepare(file: &Path, info: &Registration) {
    if let Some(existing) = read_sidecar(file)
        && existing.expires_at > now_ms()
        && sidecar_same(&existing, info)
    {
        return;
    }
    let client = Client::new(&Endpoint {
        url: info.url.clone(),
        password: info.password.clone(),
    });
    let handoff = match client
        .call(
            "experimental.persistentPty.handoff",
            Req::new().timeout(PROBE_TIMEOUT),
        )
        .await
    {
        Ok(body) => match body.get("handoff") {
            Some(Value::Null) => Some(Value::Null),
            Some(h)
                if is_handoff(h)
                    && h.get("expiresAt").and_then(Value::as_f64).unwrap_or(0.0) > now_ms() =>
            {
                Some(h.clone())
            }
            _ => None,
        },
        Err(_) => None,
    };
    let handoff = match handoff {
        Some(h) => h,
        None => {
            if let Some(c) = read_sidecar(file)
                && c.expires_at > now_ms()
                && sidecar_same(&c, info)
            {
                return;
            }
            tracing::warn!(
                "Background service cannot hand off persistent terminals; shutting them down before replacement"
            );
            let _ = client
                .call(
                    "experimental.persistentPty.shutdown",
                    Req::new().timeout(PROBE_TIMEOUT),
                )
                .await;
            Value::Null
        }
    };
    let expires = handoff
        .get("expiresAt")
        .and_then(Value::as_f64)
        .unwrap_or(now_ms() + 30_000.0);
    let record = serde_json::json!({
        "source": {"id": info.id, "pid": info.pid, "url": info.url},
        "handoff": handoff,
        "expiresAt": expires,
    });
    let tmp = PathBuf::from(format!(
        "{}.pty-handoff.{}.tmp",
        file.display(),
        uuid::Uuid::new_v4()
    ));
    write_private_new(&tmp, &record.to_string());
    if tokio::fs::rename(&tmp, sidecar(file)).await.is_err() {
        tracing::warn!("Failed to publish persistent terminal handoff");
    }
    let _ = tokio::fs::remove_file(&tmp).await;
}

/// `shutdownPersistentPty(options)`: best-effort, against the discovered service.
pub async fn shutdown_persistent_pty(file: &Path) {
    if let Some(endpoint) = discover(file, None).await {
        let _ = Client::new(&endpoint)
            .call("experimental.persistentPty.shutdown", Req::new())
            .await;
    }
}
