//! `auth list/login/logout/switch/export/import` (`handlers/auth/*.ts`, `form.ts`) and the
//! OAuth flow shared with `mcp auth`.

use oc_util::Global;
use serde_json::{Value, json};

use super::{cwd, pretty, report, server_args};
use crate::cli::parse::Input;
use crate::client::{Client, Req};
use crate::connection;
use crate::term::{EOL, write_stderr, write_stdout};
use crate::ui::{self, Cancelled};

mod form;
mod login;

use form::UNDEFINED;
pub use form::answer_form;
pub use login::{login, login_flow, oauth_login};

/// A failure inside a clack flow: cancelled prompt (130) or an error (`log.error` + `Failed`, 1).
pub enum Flow {
    Cancelled,
    Error(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for Flow {
    fn from(e: E) -> Flow {
        let e: anyhow::Error = e.into();
        if e.downcast_ref::<Cancelled>().is_some() {
            Flow::Cancelled
        } else {
            Flow::Error(e)
        }
    }
}

/// `handlePromptErrors` around a whole flow: an interrupted flow (`Effect.onInterrupt`, the command dropped on a stop
/// signal) also ends with `Cancelled`.
pub async fn handle_prompt_errors(
    flow: impl std::future::Future<Output = Result<(), Flow>>,
) -> i32 {
    struct Interrupted(bool);
    impl Drop for Interrupted {
        fn drop(&mut self) {
            if self.0 {
                ui::cancel("Cancelled");
            }
        }
    }
    let mut guard = Interrupted(true);
    let result = flow.await;
    guard.0 = false;
    handle(result)
}

/// `handlePromptErrors`
pub fn handle(result: Result<(), Flow>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(Flow::Cancelled) => {
            ui::cancel("Cancelled");
            130
        }
        Err(Flow::Error(e)) => {
            ui::log::error(&e.to_string());
            ui::outro("Failed");
            1
        }
    }
}

pub fn require_interactive(message: &str) -> anyhow::Result<()> {
    if ui::interactive() {
        Ok(())
    } else {
        anyhow::bail!("{message}")
    }
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn arr(v: &Value, k: &str) -> Vec<Value> {
    v.get(k)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// `loadIntegrations`: the first plugin generation (`waitForPlugins`), then integrations with `opencode-go` first.
pub async fn load_integrations(client: &Client) -> anyhow::Result<Vec<Value>> {
    let dir = cwd();
    super::wait_for_plugins(client, &dir).await;
    let mut list = arr(
        &client
            .call("integration.list", Req::new().location(&dir))
            .await?,
        "data",
    );
    list.sort_by_key(|i| if s(i, "id") == "opencode-go" { 0 } else { 1 });
    Ok(list)
}

/// `resolveIntegration(integrations, target)`
pub fn resolve_integration(integrations: &[Value], target: &str) -> anyhow::Result<Value> {
    let normalized = target.trim_end_matches('/');
    if let Some(i) = integrations.iter().find(|i| s(i, "id") == normalized) {
        return Ok(i.clone());
    }
    let matches: Vec<&Value> = integrations
        .iter()
        .filter(|i| s(i, "name").to_lowercase() == normalized.to_lowercase())
        .collect();
    match matches.len() {
        1 => Ok(matches[0].clone()),
        0 => anyhow::bail!("Integration not found: {target}"),
        _ => anyhow::bail!(
            "Integration name \"{target}\" is ambiguous: {}",
            matches
                .iter()
                .map(|i| s(i, "id"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn connections(i: &Value, kind: &str) -> Vec<Value> {
    arr(i, "connections")
        .into_iter()
        .filter(|c| s(c, "type") == kind)
        .collect()
}

/// `connectMethods`: non-`env` methods, `key` methods last.
pub fn connect_methods(i: &Value) -> Vec<Value> {
    let mut m: Vec<Value> = arr(i, "methods")
        .into_iter()
        .filter(|m| s(m, "type") != "env")
        .collect();
    m.sort_by_key(|m| s(m, "type") == "key");
    m
}

pub fn resolve_method(methods: &[Value], target: &str) -> anyhow::Result<Value> {
    let normalized = target.to_lowercase();
    let matches: Vec<&Value> = methods
        .iter()
        .filter(|m| {
            let label = m
                .get("label")
                .and_then(Value::as_str)
                .map(str::to_lowercase);
            if s(m, "type") == "key" {
                normalized == "key" || label.as_deref() == Some(normalized.as_str())
            } else {
                s(m, "id") == target || label.as_deref() == Some(normalized.as_str())
            }
        })
        .collect();
    match matches.len() {
        1 => Ok(matches[0].clone()),
        0 => {
            let available: Vec<&str> = methods
                .iter()
                .map(|m| {
                    if s(m, "type") == "key" {
                        "key"
                    } else {
                        s(m, "id")
                    }
                })
                .collect();
            let available = available.join(", ");
            anyhow::bail!(
                "Authentication method not found: {target}{}",
                if available.is_empty() {
                    String::new()
                } else {
                    format!(". Available: {available}")
                }
            )
        }
        _ => anyhow::bail!("Authentication method \"{target}\" is ambiguous"),
    }
}

// ---------------------------------------------------------------------------------------------
// list / export / import

pub async fn list(global: &Global, input: &Input) -> anyhow::Result<i32> {
    let inner = async {
        let server = connection::resolve(global, server_args(input)).await?;
        let integrations: Vec<Value> = load_integrations(&server.client())
            .await?
            .into_iter()
            .filter(|i| !arr(i, "connections").is_empty())
            .collect();
        if input.str("format").as_deref() == Some("json") {
            let rows: Vec<Value> = integrations
                .iter()
                .map(|i| json!({"id": i.get("id"), "name": i.get("name"), "connections": i.get("connections")}))
                .collect();
            write_stdout(&format!("{}{EOL}", pretty(&Value::Array(rows))));
            return Ok::<(), anyhow::Error>(());
        }
        let mut rows = vec![];
        for i in &integrations {
            for c in arr(i, "connections") {
                let credential = s(&c, "type") == "credential";
                rows.push((
                    s(i, "name").to_string(),
                    if credential {
                        s(&c, "label")
                    } else {
                        s(&c, "name")
                    }
                    .to_string(),
                    if credential { "stored" } else { "environment" },
                ));
            }
        }
        if rows.is_empty() {
            write_stdout(&format!("No authenticated integrations{EOL}"));
            return Ok(());
        }
        let width = rows
            .iter()
            .map(|r| r.0.encode_utf16().count())
            .max()
            .unwrap_or(0)
            + 2;
        let lines: Vec<String> = rows
            .iter()
            .map(|(n, src, t)| format!("{}{}{t}", pad(n, width), pad(src, 28)))
            .collect();
        write_stdout(&format!("{}{EOL}", lines.join(EOL)));
        Ok(())
    };
    Ok(match inner.await {
        Ok(()) => 0,
        Err(e) => report(e),
    })
}

/// `String.prototype.padEnd` (UTF-16 length).
pub fn pad(s: &str, width: usize) -> String {
    let len = s.encode_utf16().count();
    format!("{s}{}", " ".repeat(width.saturating_sub(len)))
}

pub async fn export(global: &Global, input: &Input) -> anyhow::Result<i32> {
    let inner = async {
        let server = connection::resolve(global, server_args(input)).await?;
        let client = server.client();
        let integration = match input.str("target") {
            Some(t) => Some(
                s(
                    &resolve_integration(&load_integrations(&client).await?, &t)?,
                    "id",
                )
                .to_string(),
            ),
            None => None,
        };
        let all = client.call("credential.list", Req::new()).await?;
        let credentials: Vec<Value> = all
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|c| {
                integration
                    .as_deref()
                    .is_none_or(|id| s(c, "integrationID") == id)
            })
            .collect();
        if crate::term::stdout_is_tty() {
            write_stderr(&format!(
                "Warning: the output contains secrets; redirect it to a file or pipe it to auth import{EOL}"
            ));
        }
        write_stdout(&format!("{}{EOL}", pretty(&Value::Array(credentials))));
        Ok::<(), anyhow::Error>(())
    };
    Ok(match inner.await {
        Ok(()) => 0,
        Err(e) => report(e),
    })
}

pub async fn import(global: &Global, input: &Input) -> anyhow::Result<i32> {
    let inner = async {
        let file = input.str("file");
        if file.is_none() && crate::term::stdin_is_tty() {
            anyhow::bail!("Pipe auth export output into stdin or pass a file to import");
        }
        let text = match &file {
            Some(f) => tokio::fs::read_to_string(f).await?,
            None => {
                let mut t = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut t)?;
                t
            }
        };
        let mut entries: Vec<Value> = serde_json::from_str(&text)?;
        for e in entries.iter_mut() {
            if !(e.get("id").is_some_and(Value::is_string)
                && e.get("integrationID").is_some_and(Value::is_string)
                && e.get("value").is_some_and(Value::is_object))
            {
                anyhow::bail!("Expected an array of credential entries");
            }
            // `CredentialLegacy.Entry`: files exported before v2.1 keep key form answers in `configuration`.
            match serde_json::from_value::<oc_ai::credentials::CredentialValue>(e["value"].clone())
            {
                Ok(value) => e["value"] = serde_json::to_value(value)?,
                Err(_) => anyhow::bail!("Expected an array of credential entries"),
            }
        }
        let server = connection::resolve(global, server_args(input)).await?;
        let client = server.client();
        let existing = arr(&client.call("credential.list", Req::new()).await?, "data");
        let ids: std::collections::HashSet<String> =
            existing.iter().map(|c| s(c, "id").to_string()).collect();
        let integrations: std::collections::HashSet<String> = existing
            .iter()
            .map(|c| s(c, "integrationID").to_string())
            .collect();
        let mut imported = 0;
        for c in &entries {
            if ids.contains(s(c, "id")) {
                continue;
            }
            let activate = c.get("active").and_then(Value::as_bool).unwrap_or(false)
                && !integrations.contains(s(c, "integrationID"));
            let body = json!({
                "id": c.get("id"), "integrationID": c.get("integrationID"), "label": c.get("label"),
                "value": c.get("value"), "activate": activate,
            });
            match client
                .call("credential.create", Req::new().body(body))
                .await
            {
                Ok(_) => imported += 1,
                Err(e) if e.tag() == Some("ConflictError") || e.status() == Some(409) => {}
                Err(e) => return Err(e.into()),
            }
        }
        let skipped = entries.len() - imported;
        write_stderr(&format!(
            "Imported {imported} {}{}{EOL}",
            if imported == 1 {
                "credential"
            } else {
                "credentials"
            },
            if skipped > 0 {
                format!(", skipped {skipped} already present")
            } else {
                String::new()
            }
        ));
        Ok(())
    };
    Ok(match inner.await {
        Ok(()) => 0,
        Err(e) => report(e),
    })
}

// ---------------------------------------------------------------------------------------------
// logout / switch

fn choose_integration(integrations: &[Value], target: Option<&str>) -> Result<Value, Flow> {
    if let Some(t) = target {
        return Ok(resolve_integration(integrations, t)?);
    }
    let configured: Vec<&Value> = integrations
        .iter()
        .filter(|i| !connections(i, "credential").is_empty())
        .collect();
    if configured.is_empty() {
        return Err(Flow::Error(anyhow::anyhow!("No stored credentials found")));
    }
    let choices: Vec<ui::Choice> = configured
        .iter()
        .map(|i| ui::Choice {
            value: s(i, "id").into(),
            label: s(i, "name").into(),
            hint: Some(
                connections(i, "credential")
                    .iter()
                    .map(|c| s(c, "label").to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
        })
        .collect();
    let id = ui::autocomplete(ui::Out::Stdout, "Select integration", &choices, Some(8))?;
    Ok(resolve_integration(
        &configured.into_iter().cloned().collect::<Vec<_>>(),
        id.as_deref().unwrap_or(UNDEFINED),
    )?)
}

fn choose_credential(
    integration: &Value,
    action: &str,
    target: Option<&str>,
) -> Result<String, Flow> {
    let name = s(integration, "name");
    let credentials = connections(integration, "credential");
    if credentials.is_empty() {
        let env: Vec<String> = connections(integration, "env")
            .iter()
            .map(|c| s(c, "name").to_string())
            .collect();
        if !env.is_empty() && action == "log out" {
            return Err(Flow::Error(anyhow::anyhow!(
                "{name} is authenticated through {}; unset the environment variable to disconnect",
                env.join(", ")
            )));
        }
        return Err(Flow::Error(anyhow::anyhow!(
            "No stored credentials for {name}"
        )));
    }
    if let Some(t) = target {
        if let Some(c) = credentials.iter().find(|c| s(c, "id") == t) {
            return Ok(s(c, "id").into());
        }
        let matches: Vec<&Value> = credentials
            .iter()
            .filter(|c| s(c, "label").to_lowercase() == t.to_lowercase())
            .collect();
        return match matches.len() {
            1 => Ok(s(matches[0], "id").into()),
            0 => Err(Flow::Error(anyhow::anyhow!(
                "Credential not found for {name}: {t}"
            ))),
            _ => Err(Flow::Error(anyhow::anyhow!(
                "Credential label \"{t}\" is ambiguous. Use an ID: {}",
                matches
                    .iter()
                    .map(|c| s(c, "id"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
        };
    }
    let choices: Vec<ui::Choice> = credentials
        .iter()
        .enumerate()
        .map(|(i, c)| ui::Choice {
            value: s(c, "id").into(),
            label: if i == 0 {
                format!("{} (active)", s(c, "label"))
            } else {
                s(c, "label").into()
            },
            hint: Some(s(c, "id").into()),
        })
        .collect();
    Ok(ui::autocomplete(
        ui::Out::Stdout,
        &format!("Select {name} account to {action}"),
        &choices,
        Some(8),
    )?
    .unwrap_or_else(|| UNDEFINED.to_string()))
}

async fn account(global: &Global, input: &Input, switch: bool) -> Result<(), Flow> {
    let target = input.str("target");
    let credential = input.str("credential");
    if target.is_none() {
        require_interactive(
            "Pass an integration ID or name when running without an interactive terminal",
        )?;
    }
    if credential.is_none() {
        require_interactive(
            "Pass a credential ID or label when running without an interactive terminal",
        )?;
    }
    ui::intro(if switch {
        "Switch account"
    } else {
        "Log out of an account"
    });
    let server = connection::resolve(global, server_args(input)).await?;
    let client = server.client();
    let integrations = load_integrations(&client).await?;
    let integration = choose_integration(&integrations, target.as_deref())?;
    let id = choose_credential(
        &integration,
        if switch { "switch to" } else { "log out" },
        credential.as_deref(),
    )?;
    let name = s(&integration, "name");
    if switch {
        let sp = ui::Spinner::start("Switching account...");
        match client
            .call("credential.activate", Req::new().path("credentialID", &id))
            .await
        {
            Ok(_) => sp.stop(&format!("Switched account for {name}"), 0),
            Err(e) => {
                sp.stop("Failed to switch account", 1);
                return Err(e.into());
            }
        }
    } else {
        let sp = ui::Spinner::start("Removing credential...");
        match client
            .call("credential.remove", Req::new().path("credentialID", &id))
            .await
        {
            Ok(_) => sp.stop(&format!("Removed account from {name}"), 0),
            Err(e) => {
                sp.stop("Failed to remove credential", 1);
                return Err(e.into());
            }
        }
    }
    ui::outro("Done");
    Ok(())
}

pub async fn logout(global: &Global, input: &Input) -> anyhow::Result<i32> {
    Ok(handle_prompt_errors(account(global, input, false)).await)
}

pub async fn switch(global: &Global, input: &Input) -> anyhow::Result<i32> {
    Ok(handle_prompt_errors(account(global, input, true)).await)
}

#[cfg(test)]
mod tests;
