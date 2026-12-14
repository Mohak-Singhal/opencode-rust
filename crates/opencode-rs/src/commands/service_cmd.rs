//! `service start/status/stop/restart/get/set/unset`: managing the background service and its
//! config.

use oc_util::Global;

use super::pair::set_remote;
use super::pretty;
use crate::cli::parse::Input;
use crate::service;
use crate::service::{Pty, ServiceConfig};
use crate::term::{EOL, write_stdout};

pub(super) async fn service_start(global: &Global) -> anyhow::Result<i32> {
    let endpoint = service::ensure(&ServiceConfig::new(global).options(false), None).await?;
    write_stdout(&format!("{}{EOL}", endpoint.url));
    Ok(0)
}

pub(super) async fn service_status(global: &Global) -> anyhow::Result<i32> {
    let options = ServiceConfig::new(global).options(false);
    let found = service::discover(&options.file, None).await;
    write_stdout(&format!(
        "{}{EOL}",
        found.map(|e| e.url).unwrap_or_else(|| "stopped".into())
    ));
    Ok(0)
}

pub(super) async fn service_stop(global: &Global) -> anyhow::Result<i32> {
    let options = ServiceConfig::new(global).options(false);
    service::shutdown_persistent_pty(&options.file).await;
    service::stop(&options.file, Pty::Clear).await?;
    Ok(0)
}

pub(super) async fn service_restart(global: &Global) -> anyhow::Result<i32> {
    let endpoint = restart_service(&ServiceConfig::new(global).options(false)).await?;
    write_stdout(&format!("{}{EOL}", endpoint.url));
    Ok(0)
}

/// `service restart`: stop the service (and its persistent terminals), then start it again.
pub(crate) async fn restart_service(
    options: &service::EnsureOptions,
) -> anyhow::Result<crate::client::Endpoint> {
    service::shutdown_persistent_pty(&options.file).await;
    service::stop(&options.file, Pty::Clear).await?;
    service::ensure(options, None).await
}

/// `disableRemote`: forgets the route; having had remote access on counts as accepting it.
pub(super) fn disable_remote(info: &mut crate::service::ServiceInfo) {
    if info.remote.take().is_some() {
        info.remote_accepted = Some(true);
    }
}

const KEYS: &[&str] = &[
    "disabled", "remote", "hostname", "port", "password", "cors", "env",
];

fn config_key(key: &str) -> anyhow::Result<&'static str> {
    KEYS.iter()
        .copied()
        .find(|k| *k == key)
        .ok_or_else(|| anyhow::anyhow!("Unknown service config key: {key}"))
}

pub(super) async fn service_get(global: &Global, input: &Input) -> anyhow::Result<i32> {
    let config = ServiceConfig::new(global);
    let key = input.str("key");
    let name = input.str("name");
    let out = match key {
        None => {
            let mut info = config.read();
            info.password = None;
            let mut v = serde_json::to_value(&info)?;
            if info.remote.is_some() {
                v["remote"] = serde_json::json!({});
            }
            pretty(&v)
        }
        Some(key) => {
            let selected = config_key(&key)?;
            if selected != "env" && name.is_some() {
                anyhow::bail!("Usage: opencode-rs service get {selected}");
            }
            let info = config.read();
            match selected {
                "disabled" => info.disabled.unwrap_or(false).to_string(),
                "remote" => info.remote.is_some().to_string(),
                "hostname" => info.hostname.unwrap_or_default(),
                "port" => info.port.map(|p| p.to_string()).unwrap_or_default(),
                "password" => config.password(None)?,
                "cors" => pretty(&serde_json::to_value(info.cors.unwrap_or_default())?),
                _ => {
                    let env = info.env.unwrap_or_default();
                    match name {
                        None => pretty(&serde_json::to_value(env)?),
                        Some(n) => env.get(&n).cloned().unwrap_or_default(),
                    }
                }
            }
        }
    };
    write_stdout(&format!("{out}{EOL}"));
    Ok(0)
}

pub(super) async fn stop_service(config: &ServiceConfig) -> anyhow::Result<()> {
    service::stop(&config.options(false).file, Pty::Clear).await
}

pub(super) async fn service_set(global: &Global, input: &Input) -> anyhow::Result<i32> {
    let config = ServiceConfig::new(global);
    let key = input.str("key").unwrap_or_default();
    let value = input.str("value").unwrap_or_default();
    let nested = input.str("nestedValue");
    let selected = config_key(&key)?;
    if selected != "env" && nested.is_some() {
        anyhow::bail!("Usage: opencode-rs service set {selected} <value>");
    }
    match selected {
        "disabled" => {
            if value != "true" && value != "false" {
                anyhow::bail!("Disabled must be true or false");
            }
            if value == "true" {
                stop_service(&config).await?;
            }
            let mut info = config.read();
            info.disabled = Some(value == "true");
            config.write(&info)?;
        }
        "remote" => {
            if value != "true" && value != "false" {
                anyhow::bail!("Remote must be true or false");
            }
            // Ask the running service first, if one is up, so a deny policy refuses before the tunnel is set up.
            if value == "true" {
                super::remote_policy::assert_remote_allowed(global, &config, None).await?;
            }
            set_remote(&config, value == "true").await?;
        }
        "hostname" => {
            stop_service(&config).await?;
            let mut info = config.read();
            info.hostname = Some(value);
            config.write(&info)?;
        }
        "port" => {
            let port = js_number(&value);
            if !port.is_some_and(|p| p.fract() == 0.0 && (1.0..=65_535.0).contains(&p)) {
                anyhow::bail!("Port must be between 1 and 65535");
            }
            stop_service(&config).await?;
            let mut info = config.read();
            info.port = port.map(|p| p as i64);
            config.write(&info)?;
        }
        "password" => {
            stop_service(&config).await?;
            config.password(Some(&value))?;
        }
        "env" => {
            let Some(nested) = nested else {
                anyhow::bail!("Usage: opencode-rs service set env <key> <value>")
            };
            stop_service(&config).await?;
            let mut info = config.read();
            info.env
                .get_or_insert_with(Default::default)
                .insert(value, nested);
            config.write(&info)?;
        }
        _ => {
            let cors: Vec<String> = value.split(',').map(|o| o.trim().to_string()).collect();
            let bad = cors.iter().any(|origin| match url::Url::parse(origin) {
                Err(_) => true,
                Ok(u) => {
                    !matches!(u.scheme(), "http" | "https")
                        || u.origin().ascii_serialization() != *origin
                }
            });
            if bad {
                anyhow::bail!(
                    "CORS must be a comma-separated list of HTTP(S) origins without paths or trailing slashes"
                );
            }
            stop_service(&config).await?;
            let mut info = config.read();
            info.cors = Some(cors);
            config.write(&info)?;
        }
    }
    Ok(0)
}

/// JS `Number(value)` for decimal strings (trimmed; empty → 0).
pub(super) fn js_number(v: &str) -> Option<f64> {
    let t = v.trim();
    if t.is_empty() {
        return Some(0.0);
    }
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        return i64::from_str_radix(hex, 16).ok().map(|n| n as f64);
    }
    if t.chars()
        .any(|c| c.is_ascii_alphabetic() && c != 'e' && c != 'E')
    {
        return if t == "Infinity" || t == "+Infinity" {
            Some(f64::INFINITY)
        } else {
            None
        };
    }
    t.parse::<f64>().ok()
}

pub(super) async fn service_unset(global: &Global, input: &Input) -> anyhow::Result<i32> {
    let config = ServiceConfig::new(global);
    let key = input.str("key").unwrap_or_default();
    let name = input.str("name");
    let selected = config_key(&key)?;
    if selected != "env" && name.is_some() {
        anyhow::bail!("Usage: opencode-rs service unset {selected}");
    }
    if selected == "env" && name.is_none() {
        anyhow::bail!("Usage: opencode-rs service unset env <key>");
    }
    if selected != "disabled" {
        stop_service(&config).await?;
    }
    let mut info = config.read();
    match selected {
        "disabled" => info.disabled = None,
        "remote" => disable_remote(&mut info),
        "hostname" => info.hostname = None,
        "port" => info.port = None,
        "password" => info.password = None,
        "cors" => info.cors = None,
        _ => {
            let mut env = info.env.take().unwrap_or_default();
            env.shift_remove(name.as_deref().unwrap_or(""));
            info.env = (!env.is_empty()).then_some(env);
        }
    }
    config.write(&info)?;
    Ok(0)
}
