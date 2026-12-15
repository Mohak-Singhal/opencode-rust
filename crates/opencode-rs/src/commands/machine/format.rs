//! Machine command output formatting (split from `machine` for size):
//! update/add/list/details rendering and error reporting.

use serde_json::{Value, json};

use crate::client::ClientError;
use crate::term::{EOL, write_stderr};

use super::{Failure, MACHINE_LINK_PATH};

/// `describeNow`: what a machine that did not come back is doing instead.
pub(super) fn describe_now(status: Option<&Value>) -> String {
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

pub(super) fn is_iroh(entry: &Value) -> bool {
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
pub(super) fn format_expiry(expires: i64, now: i64) -> String {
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

pub(super) fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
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
pub(super) fn report_machine_error(error: &Failure, name: Option<&str>) -> i32 {
    write_stderr(&format!("{}{EOL}", format_machine_error(error, name)));
    1
}
