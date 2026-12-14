//! `models`, `reload` and `api`: listing models, reloading the server and raw API calls by
//! operation.

use oc_util::Global;
use serde_json::Value;

use super::debug::wait_for_plugins;
use super::{cwd, server_args};
use crate::cli::parse::Input;
use crate::client::Req;
use crate::connection;
use crate::connection::Mismatch;
use crate::term::{EOL, write_stderr, write_stdout};

pub(super) async fn models(global: &Global, input: &Input) -> anyhow::Result<i32> {
    let server = connection::resolve(global, server_args(input)).await?;
    wait_for_plugins(&server.client(), &cwd()).await;
    let response = server
        .client()
        .call("model.list", Req::new().location(&cwd()))
        .await?;
    let mut models: Vec<String> = response
        .get("data")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|m| {
                    format!(
                        "{}/{}",
                        m.get("providerID").and_then(Value::as_str).unwrap_or(""),
                        m.get("id").and_then(Value::as_str).unwrap_or("")
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    models.sort_by(|a, b| crate::term::locale_cmp(a, b));
    if !models.is_empty() {
        write_stdout(&format!("{}{EOL}", models.join(EOL)));
    }
    Ok(0)
}

pub(super) async fn reload(global: &Global, input: &Input) -> anyhow::Result<i32> {
    let server = connection::resolve(global, server_args(input)).await?;
    server.client().call("location.reload", Req::new()).await?;
    write_stdout(&format!("Configuration reloaded{EOL}"));
    Ok(0)
}

const METHODS: &[&str] = &["delete", "get", "head", "options", "patch", "post", "put"];

/// `interpolate(path, params)`
pub fn interpolate(
    path: &str,
    params: &indexmap::IndexMap<String, String>,
) -> anyhow::Result<String> {
    let mut used = std::collections::HashSet::new();
    let mut out = String::new();
    let mut rest = path;
    while let Some(start) = rest.find('{') {
        let Some(end) = rest[start..].find('}') else {
            break;
        };
        let name = &rest[start + 1..start + end];
        out.push_str(&rest[..start]);
        let value = params
            .get(name)
            .ok_or_else(|| anyhow::anyhow!("Missing path parameter: {name}"))?;
        used.insert(name.to_string());
        out.push_str(&crate::client::encode_component(value));
        rest = &rest[start + end + 1..];
    }
    out.push_str(rest);
    let query: Vec<(&String, &String)> = params
        .iter()
        .filter(|(k, _)| !used.contains(k.as_str()))
        .collect();
    if query.is_empty() {
        return Ok(out);
    }
    let mut s = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in query {
        s.append_pair(k, v);
    }
    Ok(format!("{out}?{}", s.finish()))
}

pub fn resolve_operation(
    spec: &Value,
    operation: &str,
    params: &indexmap::IndexMap<String, String>,
) -> anyhow::Result<(String, String)> {
    if let Some(paths) = spec.get("paths").and_then(Value::as_object) {
        for (path, ops) in paths {
            let Some(ops) = ops.as_object() else { continue };
            for (method, op) in ops {
                if !METHODS.contains(&method.as_str())
                    || op.get("operationId").and_then(Value::as_str) != Some(operation)
                {
                    continue;
                }
                return Ok((method.to_uppercase(), interpolate(path, params)?));
            }
        }
    }
    anyhow::bail!("Operation not found: {operation}")
}

pub(super) async fn api(global: &Global, input: &Input) -> anyhow::Result<i32> {
    let mut args = server_args(input);
    args.mismatch = Some(Mismatch::Ignore);
    let server = connection::resolve(global, args).await?;
    let client = server.client();
    let params = input.map("param").unwrap_or_default();
    let request = input.list("request");
    let (method, path) = if request.len() == 2
        && METHODS.contains(&request[0].to_lowercase().as_str())
        && request[1].starts_with('/')
    {
        (request[0].to_uppercase(), request[1].clone())
    } else {
        if request.len() != 1 {
            anyhow::bail!("Expected an operation name or an HTTP method and path");
        }
        let auth: Vec<(String, String)> = server
            .endpoint
            .authorization()
            .map(|a| vec![("authorization".to_string(), a)])
            .unwrap_or_default();
        let response = client.raw("GET", "/openapi.json", &auth, None).await?;
        if !response.status().is_success() {
            anyhow::bail!(
                "Failed to load OpenAPI document: HTTP {}",
                response.status().as_u16()
            );
        }
        let spec: Value = response.json().await?;
        resolve_operation(&spec, &request[0], &params)?
    };
    let mut headers: indexmap::IndexMap<String, (String, String)> = indexmap::IndexMap::new();
    if let Some(a) = server.endpoint.authorization() {
        headers.insert("authorization".into(), ("authorization".into(), a));
    }
    for h in input.list("header") {
        let index = h
            .find(':')
            .filter(|i| *i >= 1)
            .ok_or_else(|| anyhow::anyhow!("Invalid header, expected name:value: {h}"))?;
        let name = h[..index].trim().to_string();
        headers.insert(
            name.to_lowercase(),
            (name, h[index + 1..].trim().to_string()),
        );
    }
    let body = input.str("data");
    if body.is_some() && !headers.contains_key("content-type") {
        headers.insert(
            "content-type".into(),
            ("content-type".into(), "application/json".into()),
        );
    }
    let list: Vec<(String, String)> = headers.into_values().collect();
    let mut response = client.raw(&method, &path, &list, body).await?;
    let status = response.status();
    use std::io::Write as _;
    while let Some(chunk) = response.chunk().await? {
        if let Err(error) = std::io::stdout().write_all(&chunk) {
            if error.kind() == std::io::ErrorKind::BrokenPipe {
                return Ok(0);
            }
            return Err(error.into());
        }
    }
    if let Err(error) = std::io::stdout().flush() {
        if error.kind() == std::io::ErrorKind::BrokenPipe {
            return Ok(0);
        }
        return Err(error.into());
    }
    if !status.is_success() {
        write_stderr(&format!(
            "HTTP {} {}{EOL}",
            status.as_u16(),
            status.canonical_reason().unwrap_or("")
        ));
        return Ok(1);
    }
    Ok(0)
}
