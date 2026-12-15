//! `machine add|list|remove` (2.4.1 `cli/src/commands/handlers/machine/*.ts`): pairs remote machines with the
//! server through its `experimental.machine.*` routes.
//!
//! opencode-rs's server has no machines (upstream ships only the home side, and no worker to link with), so it answers these
//! routes as a release build with the `machines` flag off: every command ends with the "disabled on this server"
//! message. Against an upstream server with the flag on they work as upstream's do.

use std::time::Duration;

use futures::{StreamExt, stream};
use oc_util::Global;
use serde_json::{Value, json};

use crate::cli::parse::Input;
use crate::client::{Client, ClientError, Req};
use crate::connection::{self, Args};
use crate::service::ServiceConfig;
use crate::term::{EOL, write_stderr, write_stdout};

/// `MACHINE_LINK_PATH`
mod format;

pub use format::{
    AddOutput, format_machine_add, format_machine_details, format_machine_list,
    format_machine_update, format_machine_update_error, is_loopback, machine_reach,
};
use format::{describe_now, report_machine_error, str_field};
#[cfg(test)]
pub use format::{format_error_body, format_machine_error};
#[cfg(test)]
use format::{format_expiry, is_iroh};
pub const MACHINE_LINK_PATH: &str = "/api/experimental/machine/link";

/// What a failing handler step gives `reportMachineError`: a client error keeps the server's decoded body.
#[derive(Debug)]
pub enum Failure {
    Client(ClientError),
    Other(String),
}

impl From<ClientError> for Failure {
    fn from(e: ClientError) -> Self {
        Failure::Client(e)
    }
}

impl From<anyhow::Error> for Failure {
    fn from(e: anyhow::Error) -> Self {
        match e.downcast::<ClientError>() {
            Ok(c) => Failure::Client(c),
            Err(e) => Failure::Other(e.to_string()),
        }
    }
}

/// `ensureMachineClient`: a machine needs a server that keeps running, so a private standalone server is refused,
/// and so is a disabled background service unless `--server` names another server.
async fn ensure_client(global: &Global) -> Result<(connection::Resolved, Client), Failure> {
    let settings = crate::cli::settings();
    if settings.standalone.unwrap_or(false) {
        return Err(Failure::Other(
            "--standalone starts a server for this command only; a machine needs one that keeps running.".into(),
        ));
    }
    if settings.server.is_none() && ServiceConfig::new(global).read().disabled == Some(true) {
        return Err(Failure::Other(
            "Managing machines requires the background service; run `opencode-rs service unset disabled` first.".into(),
        ));
    }
    let server = connection::resolve(global, Args::default()).await?;
    let client = server.client();
    Ok((server, client))
}

/// `serverURLs(client, url)`: the `--url` given, else the server's own URLs.
async fn server_urls(client: &Client, url: Option<String>) -> Result<Vec<String>, Failure> {
    if let Some(url) = url {
        return Ok(vec![url]);
    }
    // `Effect.tryPromise` without a `catch`: the failure is an `UnknownError` with Effect's own message.
    let info = client
        .call("server.info", Req::new())
        .await
        .map_err(|_| Failure::Other("An error occurred in Effect.tryPromise".into()))?;
    Ok(info
        .get("urls")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|u| u.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default())
}

pub async fn add(global: &Global, input: &Input) -> anyhow::Result<i32> {
    let name = input.str("name").unwrap_or_default();
    let run = async {
        let (_server, client) = ensure_client(global).await?;
        let urls = server_urls(&client, input.str("url")).await?;
        let reach = machine_reach(&urls);
        let mut body = json!({ "name": name, "reach": reach });
        if input.flag("replace") {
            body["replace"] = Value::Bool(true);
        }
        let invited = client
            .call("experimental.machine.add", Req::new().body(body))
            .await?;
        let data = invited.get("data").cloned().unwrap_or(Value::Null);
        // A server from before this field existed returns none; show what was sent.
        let shown = data
            .get("reach")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or(reach);
        write_stdout(&format_machine_add(&AddOutput {
            name: data.get("name").and_then(Value::as_str).unwrap_or_default(),
            join: data.get("join").and_then(Value::as_str).unwrap_or_default(),
            expires: data.get("expires").and_then(Value::as_f64).unwrap_or(0.0) as i64,
            reach: &shown,
            tty: crate::term::stdout_is_tty(),
            now: None,
        }));
        Ok::<(), Failure>(())
    };
    Ok(run
        .await
        .map_or_else(|e| report_machine_error(&e, Some(&name)), |()| 0))
}

pub async fn list(global: &Global, _input: &Input) -> anyhow::Result<i32> {
    let run = async {
        let (_server, client) = ensure_client(global).await?;
        let machines = client.call("experimental.machine.list", Req::new()).await?;
        let machines = machines
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        write_stdout(&format!("{}{EOL}", format_machine_list(&machines)));
        Ok::<(), Failure>(())
    };
    Ok(run
        .await
        .map_or_else(|e| report_machine_error(&e, None), |()| 0))
}

pub async fn remove(global: &Global, input: &Input) -> anyhow::Result<i32> {
    let name = input.str("name").unwrap_or_default();
    let run = async {
        let (_server, client) = ensure_client(global).await?;
        client
            .call(
                "experimental.machine.remove",
                Req::new().path("name", name.clone()),
            )
            .await?;
        write_stdout(&format!("Removed machine {name}.{EOL}"));
        Ok::<(), Failure>(())
    };
    Ok(run
        .await
        .map_or_else(|e| report_machine_error(&e, Some(&name)), |()| 0))
}

/// How `--wait` polls the machine list: every two seconds, for at most 90 seconds.
const UPDATE_WAIT: Wait = Wait {
    interval: Duration::from_secs(2),
    attempts: 45,
};

/// How many machines `--all` asks to update at once (`update.ts` `CONCURRENCY`).
const UPDATE_CONCURRENCY: usize = 4;

#[derive(Clone, Copy)]
struct Wait {
    interval: Duration,
    attempts: u32,
}

/// Asks each targeted machine's worker to update, prints each answer, and with `--wait` polls until every machine
/// that is not already up to date is online on its new version (`update.ts` `runMachineUpdate`).
pub async fn update(global: &Global, input: &Input) -> anyhow::Result<i32> {
    let name = input.str("name").filter(|s| !s.is_empty());
    let run = async {
        let (_server, client) = ensure_client(global).await?;
        let targets = update_targets(&client, name.as_deref(), input.flag("all")).await?;
        let version = input.str("to").filter(|v| !v.is_empty());
        let force = input.flag("force");
        let mut pending: Vec<(usize, String, String)> = Vec::new();
        let mut failed = false;
        // Upstream asks at most `CONCURRENCY` machines at once and prints each answer as it arrives
        // (`Effect.forEach(..., { concurrency: 4 })` with the tap inside); `buffer_unordered` keeps that
        // shape while the queued updates wait for an active one to finish.
        let updates_client = client.clone();
        let mut updates = stream::iter(targets.iter().cloned().enumerate())
            .map(move |(index, target)| {
                let client = updates_client.clone();
                let version = version.clone();
                async move {
                    let mut body = json!({ "mode": if force { "force" } else { "drain" } });
                    if let Some(version) = &version {
                        body["version"] = json!(version);
                    }
                    let result = client
                        .call(
                            "experimental.machine.update",
                            Req::new().path("name", target.clone()).body(body),
                        )
                        .await;
                    (index, target, result)
                }
            })
            .buffer_unordered(UPDATE_CONCURRENCY);
        while let Some((index, target, result)) = updates.next().await {
            match result {
                Ok(body) => {
                    let result = body.get("data").cloned().unwrap_or(Value::Null);
                    write_stdout(&format!("{}{EOL}", format_machine_update(&result)));
                    let state = str_field(&result, "state").unwrap_or_default();
                    if state != "up-to-date" {
                        pending.push((
                            index,
                            str_field(&result, "machine").unwrap_or(&target).to_string(),
                            str_field(&result, "version")
                                .unwrap_or_default()
                                .to_string(),
                        ));
                    }
                }
                Err(error) => {
                    write_stderr(&format!(
                        "{}{EOL}",
                        format_machine_update_error(&error, Some(&target))
                    ));
                    failed = true;
                }
            }
        }
        if input.flag("wait") {
            failed |= wait_for_reconnect(
                || async { machine_list(&client).await },
                in_target_order(pending),
                UPDATE_WAIT,
            )
            .await?;
        }
        Ok::<bool, Failure>(failed)
    };
    Ok(match run.await {
        Ok(true) => 1,
        Ok(false) => 0,
        Err(error) => report_machine_error(&error, name.as_deref()),
    })
}

/// `select`: the named machine, or every online one with `--all`, printing each skipped machine and why.
async fn update_targets(
    client: &Client,
    name: Option<&str>,
    all: bool,
) -> Result<Vec<String>, Failure> {
    if name.is_some() && all {
        return Err(Failure::Other(
            "Pass a machine name or --all, not both.".into(),
        ));
    }
    if let Some(name) = name {
        return Ok(vec![name.to_string()]);
    }
    if !all {
        return Err(Failure::Other(
            "Pass a machine name, or --all to update every online machine.".into(),
        ));
    }
    let machines = machine_list(client).await?;
    let mut online = Vec::new();
    for machine in &machines {
        let id = str_field(machine, "id").unwrap_or_default();
        let status = machine.get("status").cloned().unwrap_or(Value::Null);
        let kind = str_field(&status, "type").unwrap_or_default();
        if kind == "online" {
            online.push(id.to_string());
            continue;
        }
        let reason = if kind == "incompatible" {
            format!(
                "incompatible, {}",
                format_machine_details(&status).unwrap_or_default()
            )
        } else {
            kind.to_string()
        };
        write_stdout(&format!("Skipping {id}: {reason}.{EOL}"));
    }
    if online.is_empty() {
        write_stdout(&format!("No online machines to update.{EOL}"));
    }
    Ok(online)
}

async fn machine_list(client: &Client) -> Result<Vec<Value>, Failure> {
    let machines = client.call("experimental.machine.list", Req::new()).await?;
    Ok(machines
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
}

/// Upstream collects `forEach` results in target order, so the `--wait` timeout lines follow the order the
/// machines were targeted in, not the order their update answers arrived in; the index carried through
/// `buffer_unordered` restores that order here.
fn in_target_order(mut pending: Vec<(usize, String, String)>) -> Vec<(String, String)> {
    pending.sort_by_key(|(index, _, _)| *index);
    pending
        .into_iter()
        .map(|(_, id, version)| (id, version))
        .collect()
}

/// `reconnect`: polls until every pending machine is online on its new version or came back incompatible. Returns
/// whether any were refused or did not come back within the attempts.
async fn wait_for_reconnect<F, Fut>(
    mut list: F,
    mut pending: Vec<(String, String)>,
    wait: Wait,
) -> Result<bool, Failure>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<Vec<Value>, Failure>>,
{
    let mut refused = false;
    let mut last: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    for attempt in 0..wait.attempts {
        if pending.is_empty() {
            break;
        }
        if attempt > 0 {
            tokio::time::sleep(wait.interval).await;
        }
        let machines = list().await?;
        for id in pending.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>() {
            let Some(machine) = machines
                .iter()
                .find(|machine| str_field(machine, "id") == Some(id.as_str()))
            else {
                continue;
            };
            let status = machine.get("status").cloned().unwrap_or(Value::Null);
            let kind = str_field(&status, "type").unwrap_or_default();
            last.insert(id.clone(), status.clone());
            let version = pending
                .iter()
                .find(|(pending, _)| *pending == id)
                .map(|(_, version)| version.clone())
                .unwrap_or_default();
            if kind == "online" && str_field(&status, "version") == Some(version.as_str()) {
                write_stdout(&format!("{id} is online on worker {version}.{EOL}"));
                pending.retain(|(pending, _)| *pending != id);
                continue;
            }
            if kind == "incompatible" {
                write_stderr(&format!(
                    "{id} came back incompatible: {}.{EOL}",
                    format_machine_details(&status).unwrap_or_default()
                ));
                refused = true;
                pending.retain(|(pending, _)| *pending != id);
            }
        }
    }
    let seconds = (wait.interval.as_secs_f64() * f64::from(wait.attempts)).round() as u64;
    for (name, version) in &pending {
        write_stderr(&format!(
            "Timed out after {seconds}s waiting for {name} to come back on worker {version}{}.{EOL}",
            describe_now(last.get(name))
        ));
    }
    Ok(refused || !pending.is_empty())
}

#[cfg(test)]
mod tests;
