//! v1 MCP server schema (`v1/config/mcp.ts`): decoding and migration, including timeouts.

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use crate::decode::{opt, opt_with, positive_int, record, req};

use super::insert_opt;

pub fn decode_mcp(value: &Value) -> Option<Map<String, Value>> {
    let o = record(value)?;
    match o.get("type")?.as_str()? {
        "local" => {
            let command: Vec<String> = req(o, "command")?;
            let cwd: Option<String> = opt(o, "cwd")?;
            let environment: Option<IndexMap<String, String>> = opt(o, "environment")?;
            let enabled: Option<bool> = opt(o, "enabled")?;
            let codemode: Option<bool> = opt(o, "codemode")?;
            let timeout = opt_with(o, "timeout", positive_int)?;
            let mut out = Map::new();
            out.insert("type".into(), json!("local"));
            out.insert("command".into(), json!(command));
            insert_opt(&mut out, "cwd", cwd.map(Value::String));
            insert_opt(&mut out, "environment", environment.map(|e| json!(e)));
            insert_opt(&mut out, "enabled", enabled.map(Value::Bool));
            insert_opt(&mut out, "codemode", codemode.map(Value::Bool));
            insert_opt(&mut out, "timeout", timeout.map(|t| json!(t)));
            Some(out)
        }
        "remote" => {
            let url: String = req(o, "url")?;
            let enabled: Option<bool> = opt(o, "enabled")?;
            let codemode: Option<bool> = opt(o, "codemode")?;
            let headers: Option<IndexMap<String, String>> = opt(o, "headers")?;
            let oauth = opt_with(o, "oauth", |v| {
                if v == &Value::Bool(false) {
                    return Some(Value::Bool(false));
                }
                let a = record(v)?;
                let mut out = Map::new();
                insert_opt(
                    &mut out,
                    "clientId",
                    opt::<String>(a, "clientId")?.map(Value::String),
                );
                insert_opt(
                    &mut out,
                    "clientSecret",
                    opt::<String>(a, "clientSecret")?.map(Value::String),
                );
                insert_opt(
                    &mut out,
                    "scope",
                    opt::<String>(a, "scope")?.map(Value::String),
                );
                insert_opt(
                    &mut out,
                    "callbackPort",
                    opt_with(a, "callbackPort", crate::schema::port)?.map(|p| json!(p)),
                );
                insert_opt(
                    &mut out,
                    "redirectUri",
                    opt::<String>(a, "redirectUri")?.map(Value::String),
                );
                Some(Value::Object(out))
            })?;
            let timeout = opt_with(o, "timeout", positive_int)?;
            let mut out = Map::new();
            out.insert("type".into(), json!("remote"));
            out.insert("url".into(), json!(url));
            insert_opt(&mut out, "enabled", enabled.map(Value::Bool));
            insert_opt(&mut out, "codemode", codemode.map(Value::Bool));
            insert_opt(&mut out, "headers", headers.map(|h| json!(h)));
            insert_opt(&mut out, "oauth", oauth);
            insert_opt(&mut out, "timeout", timeout.map(|t| json!(t)));
            Some(out)
        }
        _ => None,
    }
}

/// V1 had a single MCP timeout, so a bare number bounds every phase (`migrateMcpTimeout`).
pub fn migrate_mcp_timeout(timeout: &Value) -> Value {
    json!({ "startup": timeout, "catalog": timeout, "execution": timeout })
}

/// `ConfigMigrateV1.migrateMcp` (not yet canonicalized).
pub fn migrate_mcp(info: &Map<String, Value>) -> Value {
    let disabled = info
        .get("enabled")
        .and_then(Value::as_bool)
        .map(|e| Value::Bool(!e));
    let timeout = info.get("timeout").map(migrate_mcp_timeout);
    let mut out = Map::new();
    out.insert("type".into(), info["type"].clone());
    if info["type"] == "local" {
        out.insert("command".into(), info["command"].clone());
        insert_opt(&mut out, "cwd", info.get("cwd").cloned());
        insert_opt(&mut out, "environment", info.get("environment").cloned());
        insert_opt(&mut out, "disabled", disabled);
        insert_opt(&mut out, "codemode", info.get("codemode").cloned());
        insert_opt(&mut out, "timeout", timeout);
        return Value::Object(out);
    }
    out.insert("url".into(), info["url"].clone());
    insert_opt(&mut out, "headers", info.get("headers").cloned());
    match info.get("oauth") {
        Some(Value::Object(a)) => {
            let mut oauth = Map::new();
            insert_opt(&mut oauth, "client_id", a.get("clientId").cloned());
            insert_opt(&mut oauth, "client_secret", a.get("clientSecret").cloned());
            insert_opt(&mut oauth, "scope", a.get("scope").cloned());
            insert_opt(&mut oauth, "callback_port", a.get("callbackPort").cloned());
            insert_opt(&mut oauth, "redirect_uri", a.get("redirectUri").cloned());
            out.insert("oauth".into(), Value::Object(oauth));
        }
        Some(Value::Bool(false)) => {
            out.insert("oauth".into(), Value::Bool(false));
        }
        _ => {}
    }
    insert_opt(&mut out, "disabled", disabled);
    insert_opt(&mut out, "codemode", info.get("codemode").cloned());
    insert_opt(&mut out, "timeout", timeout);
    Value::Object(out)
}
