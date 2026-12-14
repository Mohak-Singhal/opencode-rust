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

/// `describeNow`: what a machine that did not come back is doing instead.
fn describe_now(status: Option<&Value>) -> String {
    let Some(status) = status else {
        return String::new();
    };
    match str_field(status, "type") {
        Some("online") => match str_field(status, "version") {
            Some(version) => format!("; it runs {version}"),
            None => "; it is online".into(),
        },
        Some(kind) => format!("; it is {kind}"),
        None => String::new(),
    }
}

/// `formatMachineUpdate`: the worker's answer for one machine (`common.ts`).
pub fn format_machine_update(result: &Value) -> String {
    let machine = str_field(result, "machine").unwrap_or_default();
    let version = str_field(result, "version").unwrap_or_default();
    match str_field(result, "state").unwrap_or_default() {
        "up-to-date" => format!("{machine} already runs worker {version}."),
        "downloading" => format!("{machine} is downloading worker {version}."),
        "draining" => format!(
            "{machine} has worker {version} ready and restarts once {} and {} finish.",
            plural(
                result
                    .get("runningProcesses")
                    .and_then(Value::as_i64)
                    .unwrap_or(0),
                "running command"
            ),
            plural(
                result
                    .get("activeForwards")
                    .and_then(Value::as_i64)
                    .unwrap_or(0),
                "port forward"
            )
        ),
        "restarting" => format!("{machine} is restarting on worker {version}."),
        _ => format!("{machine} is updating worker {version}."),
    }
}

/// `formatMachineUpdateError`: the server words refusals, offline machines and invalid versions itself.
pub fn format_machine_update_error(error: &ClientError, name: Option<&str>) -> String {
    let passthrough = match error {
        ClientError::Declared { status, body } => {
            matches!(status, 409 | 503)
                || (*status == 400
                    && body.get("kind").and_then(Value::as_str) == Some("invalid_version"))
        }
        _ => false,
    };
    if passthrough {
        error.to_string()
    } else {
        format_machine_error(&Failure::Client(error.clone()), name)
    }
}

/// `plural`: `1 running command`, `2 running commands`.
fn plural(count: i64, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

/// `isLoopback(hostname)` (`services/service-urls.ts`), on a WHATWG hostname (IPv6 in brackets).
pub fn is_loopback(hostname: &str) -> bool {
    hostname == "localhost"
        || hostname.ends_with(".localhost")
        || hostname.starts_with("127.")
        || hostname == "[::1]"
}

/// `new URL(raw).hostname`
fn hostname(url: &url::Url) -> Option<String> {
    let host = url.host_str()?;
    Some(match url.host() {
        Some(url::Host::Ipv6(_)) => {
            format!("[{}]", host.trim_start_matches('[').trim_end_matches(']'))
        }
        _ => host.to_string(),
    })
}

/// `machineReach(urls)`: each server URL as the link's WebSocket address (`https` → `wss`, anything else → `ws`),
/// addresses other computers can reach first and loopback ones last, without duplicates.
pub fn machine_reach(urls: &[String]) -> Vec<Value> {
    let parsed: Vec<(String, bool)> = urls
        .iter()
        .filter_map(|raw| {
            let mut url = url::Url::parse(raw).ok()?.join(MACHINE_LINK_PATH).ok()?;
            let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
            url.set_scheme(scheme).ok()?;
            let loopback = hostname(&url).is_some_and(|h| is_loopback(&h));
            Some((url.to_string(), loopback))
        })
        .collect();
    let mut seen = std::collections::HashSet::new();
    parsed
        .iter()
        .filter(|(_, loopback)| !loopback)
        .chain(parsed.iter().filter(|(_, loopback)| *loopback))
        .filter(|(href, _)| seen.insert(href.clone()))
        .map(|(href, _)| json!({ "type": "url", "url": href }))
        .collect()
}

/// The input of `formatMachineAdd`.
pub struct AddOutput<'a> {
    pub name: &'a str,
    pub join: &'a str,
    /// Epoch milliseconds.
    pub expires: i64,
    pub reach: &'a [Value],
    pub tty: bool,
    pub now: Option<i64>,
}

fn is_iroh(entry: &Value) -> bool {
    entry.get("type").and_then(Value::as_str) == Some("iroh")
}

/// `formatMachineAdd`: only the join string when stdout is not a terminal (so it can be piped), else the details.
pub fn format_machine_add(input: &AddOutput) -> String {
    if !input.tty {
        return format!("{}{EOL}", input.join);
    }
    let url_of = |entry: &Value| {
        entry
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let addresses: Vec<String> = if input.reach.is_empty() {
        vec!["  (none)".into()]
    } else {
        input
            .reach
            .iter()
            .map(|entry| {
                format!(
                    "  {}",
                    if is_iroh(entry) {
                        "iroh".into()
                    } else {
                        url_of(entry)
                    }
                )
            })
            .collect()
    };
    let reachable = |entry: &Value| {
        entry.get("type").and_then(Value::as_str) == Some("url")
            && url::Url::parse(&url_of(entry))
                .ok()
                .and_then(|u| hostname(&u))
                .is_some_and(|h| !is_loopback(&h))
    };
    let access = if input.reach.iter().any(is_iroh) {
        "Works from any network."
    } else if input.reach.iter().any(reachable) {
        "Works from computers that can reach one of these addresses."
    } else {
        "Only works on this computer. Pass --url with an address other computers can reach."
    };
    let mut lines = vec![
        format!("Machine: {}", input.name),
        format_expiry(
            input.expires,
            input
                .now
                .unwrap_or_else(|| chrono::Utc::now().timestamp_millis()),
        ),
        String::new(),
        input.join.to_string(),
        String::new(),
        access.to_string(),
        "Addresses:".to_string(),
    ];
    lines.extend(addresses);
    format!("{}{EOL}", lines.join(EOL))
}

/// `formatExpiry`: minutes left, rounded, and the local time (`toLocaleTimeString([], {hour: "2-digit",
/// minute: "2-digit"})` in Bun's en-US default locale: `01:05 PM`).
fn format_expiry(expires: i64, now: i64) -> String {
    use chrono::{Local, TimeZone, Timelike};
    let remaining = (expires - now).max(0);
    let minutes = js_round(remaining as f64 / 60_000.0) as i64;
    let at = match Local.timestamp_millis_opt(expires).single() {
        Some(t) => {
            let (pm, h12) = t.hour12();
            format!(
                "{h12:02}:{:02} {}",
                t.minute(),
                if pm { "PM" } else { "AM" }
            )
        }
        None => "Invalid Date".into(),
    };
    if minutes == 0 {
        return format!("Expires in less than a minute (at {at}).");
    }
    format!(
        "Expires in {minutes} {} (at {at}).",
        if minutes == 1 { "minute" } else { "minutes" }
    )
}

/// `Math.round`
fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// `String(n)` for the numbers `formatMachineList` prints.
fn js_number(n: f64) -> String {
    if n.is_nan() {
        "NaN".into()
    } else if n.is_infinite() {
        if n > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        }
    } else if n == n.trunc() && n.abs() < 1e21 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

/// `String.prototype.padEnd` (UTF-16 length).
fn pad_end(s: &str, width: usize) -> String {
    let len = s.encode_utf16().count();
    format!("{s}{}", " ".repeat(width.saturating_sub(len)))
}

fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// `formatMachineList`: one aligned row per machine — its name, the status word 2.4.5 uses (`unpaired`,
/// `offline`, `online`, `incompatible`), then the platform, version and carrier for a connected one.
pub fn format_machine_list(machines: &[Value]) -> String {
    if machines.is_empty() {
        return "No machines added.".into();
    }
    let id = |m: &Value| str_field(m, "id").unwrap_or_default().to_string();
    let kind = |m: &Value| {
        m.get("status")
            .and_then(|s| str_field(s, "type"))
            .unwrap_or_default()
            .to_string()
    };
    let width = |f: &dyn Fn(&Value) -> String| {
        machines
            .iter()
            .map(|m| f(m).encode_utf16().count())
            .max()
            .unwrap_or(0)
    };
    let name_width = width(&id);
    let status_width = width(&kind);
    machines
        .iter()
        .map(|machine| {
            let details = machine.get("status").and_then(format_machine_details);
            let kind = kind(machine);
            match details {
                None => format!("{}  {kind}", pad_end(&id(machine), name_width)),
                Some(details) => format!(
                    "{}  {}  {details}",
                    pad_end(&id(machine), name_width),
                    pad_end(&kind, status_width)
                ),
            }
        })
        .collect::<Vec<_>>()
        .join(EOL)
}

/// The facts after the status word: an online machine's platform, version and carrier, or why a worker was refused.
pub fn format_machine_details(status: &Value) -> Option<String> {
    match str_field(status, "type")? {
        "online" => {
            let connection = status.get("connection").filter(|c| c.is_object());
            let carrier = connection.map(|c| {
                let route = (str_field(c, "type") == Some("iroh"))
                    .then(|| c.get("route"))
                    .flatten();
                [
                    str_field(c, "type").map(String::from),
                    route.and_then(|r| str_field(r, "path")).map(String::from),
                    route
                        .and_then(|r| r.get("rtt"))
                        .and_then(Value::as_f64)
                        .map(|rtt| format!("{}ms", js_number(js_round(rtt)))),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ")
            });
            let os = str_field(status, "os").unwrap_or_default();
            let arch = str_field(status, "arch").unwrap_or_default();
            let version = str_field(status, "version").map(|v| format!("v{v}"));
            Some(
                [
                    Some(format!("{os}/{arch}")),
                    version,
                    carrier.filter(|c| !c.is_empty()),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join("  "),
            )
        }
        "incompatible" => {
            let reason = status.get("reason")?;
            if str_field(reason, "type") == Some("protocol-error") {
                return Some(
                    "worker sent a first message this server can't read; update opencode-worker on that machine"
                        .into(),
                );
            }
            let worker = reason.get("worker").and_then(Value::as_f64).unwrap_or(0.0);
            let server = reason.get("server").and_then(Value::as_f64).unwrap_or(0.0);
            let update = if worker < server {
                "update opencode-worker on that machine"
            } else {
                "update OpenCode on this server"
            };
            Some(format!(
                "worker speaks protocol {}, this server needs {}; {update}",
                js_number(worker),
                js_number(server)
            ))
        }
        _ => None,
    }
}

/// `formatMachineError` on a server error body (`_tag`, `message`, ...); `message` is `errorMessage(error)`.
pub fn format_error_body(body: Option<&Value>, message: &str, name: Option<&str>) -> String {
    let tag = body.and_then(|b| str_field(b, "_tag"));
    let quoted = |s: &str| serde_json::to_string(s).unwrap_or_default();
    match tag {
        Some("ForbiddenError") => {
            "Machines are experimental and disabled on this server. Turn them on with OPENCODE_FLAGS=machines or experimental.machines: true in your config.".into()
        }
        Some("InvalidRequestError") if body.and_then(|b| str_field(b, "kind")) == Some("invalid_name") => {
            let label = name.map(quoted).unwrap_or_else(|| "That name".into());
            format!(
                "{label} is not a valid machine name. Use lowercase letters, digits, and hyphens, starting with a letter, 2 to 63 characters, and not \"local\"."
            )
        }
        Some("MachineNotFoundError") => {
            let machine = name.or_else(|| body.and_then(|b| str_field(b, "machine"))).unwrap_or_default();
            format!("No machine named {}.", quoted(machine))
        }
        Some("ConflictError") => {
            let label = match name.or_else(|| body.and_then(|b| str_field(b, "resource"))) {
                Some(target) => format!("Machine {}", quoted(target)),
                None => "This machine".into(),
            };
            format!(
                "{label} is already paired. Pass --replace to issue a new join string; once the new computer joins, the computer currently paired stops being able to connect."
            )
        }
        _ => message.to_string(),
    }
}

/// `formatMachineError(error, name)`
pub fn format_machine_error(error: &Failure, name: Option<&str>) -> String {
    match error {
        Failure::Client(e) => format_error_body(e.body(), &e.to_string(), name),
        Failure::Other(message) => format_error_body(None, message, name),
    }
}

/// `reportMachineError`: the message on stderr, exit code 1.
fn report_machine_error(error: &Failure, name: Option<&str>) -> i32 {
    write_stderr(&format!("{}{EOL}", format_machine_error(error, name)));
    1
}

#[cfg(test)]
mod tests;
