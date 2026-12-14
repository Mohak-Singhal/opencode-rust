//! Probing a registered service (`service-probe.ts`) and discovering a usable endpoint.

use std::path::Path;
use std::time::Duration;

use oc_server::service::{Registration, read_registration};
use serde_json::Value;

use super::PROBE_TIMEOUT;
use crate::client::Endpoint;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum State {
    Ready,
    Waiting,
    Failed,
}

#[derive(Debug, Clone)]
pub struct LocalService {
    pub info: Registration,
    pub endpoint: Endpoint,
    pub version: Option<String>,
    pub state: State,
    pub compatible: bool,
}

pub struct ProbeResult {
    pub service: Option<LocalService>,
    pub timed_out: bool,
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap_or_default()
}

/// `probeResult(info, timeout)`
pub async fn probe(info: &Registration, timeout: Duration) -> ProbeResult {
    let endpoint = Endpoint {
        url: info.url.clone(),
        password: info.password.clone(),
    };
    let Ok(url) = url::Url::parse(&info.url).and_then(|u| u.join("/api/info")) else {
        return ProbeResult {
            service: None,
            timed_out: false,
        };
    };
    let mut req = http().get(url).timeout(timeout);
    if let Some(a) = endpoint.authorization() {
        req = req.header("authorization", a);
    }
    let response = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            return ProbeResult {
                service: None,
                timed_out: e.is_timeout(),
            };
        }
    };
    let status = response.status().as_u16();
    if status == 404 {
        return ProbeResult {
            service: Some(LocalService {
                info: info.clone(),
                endpoint,
                version: info.version.clone(),
                state: State::Ready,
                compatible: false,
            }),
            timed_out: false,
        };
    }
    let body: Option<Value> = match response.bytes().await {
        Ok(b) => serde_json::from_slice(&b).ok(),
        Err(e) => {
            return ProbeResult {
                service: None,
                timed_out: e.is_timeout(),
            };
        }
    };
    let Some(body) = body else {
        return ProbeResult {
            service: None,
            timed_out: false,
        };
    };
    let (Some(version), Some(pid)) = (
        body.get("version").and_then(Value::as_str),
        body.get("pid").and_then(Value::as_u64),
    ) else {
        return ProbeResult {
            service: None,
            timed_out: false,
        };
    };
    if pid != info.pid as u64 {
        return ProbeResult {
            service: None,
            timed_out: false,
        };
    }
    if let Some(v) = &info.version
        && v != version
    {
        return ProbeResult {
            service: None,
            timed_out: false,
        };
    }
    let state = if (200..300).contains(&status) {
        State::Ready
    } else if status == 500 {
        State::Failed
    } else {
        State::Waiting
    };
    ProbeResult {
        service: Some(LocalService {
            info: info.clone(),
            endpoint,
            version: Some(version.into()),
            state,
            compatible: true,
        }),
        timed_out: false,
    }
}

pub(super) fn matches_version(version: Option<&str>, required: Option<&str>) -> bool {
    match required {
        None => true,
        Some(r) => version == Some(r),
    }
}

pub(super) struct Registered {
    pub(super) info: Option<Registration>,
    pub(super) service: Option<LocalService>,
    pub(super) timed_out: bool,
}

pub(super) async fn registered(file: &Path, timeout: Duration) -> Registered {
    let Some(info) = read_registration(file) else {
        return Registered {
            info: None,
            service: None,
            timed_out: false,
        };
    };
    let r = probe(&info, timeout).await;
    Registered {
        info: Some(info),
        service: r.service,
        timed_out: r.timed_out,
    }
}

/// `Service.discover(options)`: a ready, compatible, version-matching service.
pub async fn discover(file: &Path, version: Option<&str>) -> Option<Endpoint> {
    let found = registered(file, PROBE_TIMEOUT).await.service?;
    if found.state != State::Ready
        || !found.compatible
        || !matches_version(found.version.as_deref(), version)
    {
        return None;
    }
    Some(found.endpoint)
}

/// `Service.incumbent({file, url})`: an authenticated compatible owner at `url` in any state.
pub async fn incumbent(file: &Path, url: &str, timeout: Duration) -> Option<(Endpoint, State)> {
    let mut info = read_registration(file)?;
    info.url = url.to_string();
    let found = probe(&info, timeout).await.service?;
    if !found.compatible {
        return None;
    }
    Some((found.endpoint, found.state))
}
