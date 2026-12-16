//! `pair`: the pairing QR code and the remote-access consent and URL lookup it needs.

use oc_util::Global;
use serde_json::Value;

use super::machine::is_loopback;
use super::remote_policy::assert_remote_allowed;
use super::service_cmd::{disable_remote, stop_service};
use crate::cli::parse::Input;
use crate::client::{Client, Req};
use crate::service;
use crate::service::ServiceConfig;
use crate::term::{EOL, write_stderr, write_stdout};

/// `uqr.renderUnicodeCompact(data, {border: 2})`: two modules per character (`▀ ▄ █`).
pub fn qr_compact(data: &str) -> String {
    oc_util::qr::render_unicode_compact(data, 2)
}

pub(super) async fn pair(global: &Global, input: &Input) -> anyhow::Result<i32> {
    let config = ServiceConfig::new(global);
    let info = config.read();
    if info.disabled == Some(true) {
        anyhow::bail!(
            "Pairing requires the background service; run `opencode-rs service unset disabled` first"
        );
    }
    let remote = input.flag("remote");
    let url = input.str("url");
    if remote && url.is_some() {
        anyhow::bail!("--remote cannot be combined with --url");
    }
    if remote && info.remote.is_none() {
        assert_remote_allowed(global, &config, None).await?;
        if let Consent::Refused(code) =
            remote_consent(&config, &info, input.flag("yes"), &TerminalPrompt)?
        {
            return Ok(code);
        }
        // Changing the setting restarts the service, and the ensure below starts it again with the tunnel.
        set_remote(&config, true).await?;
    }
    let endpoint = service::ensure(&config.options(false), None).await?;
    let client = Client::new(&endpoint);
    // Before waiting for the tunnel URL, so a deny policy fails immediately instead of timing out.
    if remote {
        assert_remote_allowed(global, &config, Some(&client)).await?;
    }
    let urls: Vec<String> = if remote {
        vec![remote_url(&client, &config).await?]
    } else {
        match &url {
            Some(u) => vec![u.clone()],
            None => client
                .call("server.info", Req::new())
                .await?
                .get("urls")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|u| u.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default(),
        }
    };
    let pairing = client.call("server.pair", Req::new()).await?;
    let code = pairing
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let expires = pairing
        .get("expires_in")
        .and_then(Value::as_f64)
        .unwrap_or(300.0);
    let links: Vec<String> = urls
        .iter()
        .filter_map(|u| {
            url::Url::parse(u)
                .ok()
                .and_then(|b| b.join(&format!("/auth/connect/{code}")).ok())
                .map(|l| l.to_string())
        })
        .collect();
    // Loopback URLs are useless to the scanning device, so the QR code only carries reachable addresses.
    let remote_urls: Vec<&String> = urls
        .iter()
        .filter(|u| {
            url::Url::parse(u)
                .ok()
                .and_then(|p| p.host_str().map(|h| !is_loopback(&host_display(&p, h))))
                .unwrap_or(false)
        })
        .collect();
    let mut lines = vec![
        String::new(),
        format!(
            "  Open a link to connect. Links work once and expire in {} minutes.",
            (expires / 60.0).round()
        ),
        String::new(),
    ];
    if links.is_empty() {
        lines.push("  (no server URLs)".into());
    } else {
        lines.extend(links.iter().map(|l| format!("  {l}")));
    }
    if !remote_urls.is_empty() {
        lines.push(String::new());
        let qr = qr_compact(&serde_json::json!({"code": code, "urls": remote_urls}).to_string());
        lines.push(
            qr.split('\n')
                .map(|l| format!("  {l}"))
                .collect::<Vec<_>>()
                .join(EOL),
        );
    }
    lines.push(String::new());
    write_stdout(&format!("{}{EOL}", lines.join(EOL)));
    if remote || url.is_some() {
        return Ok(0);
    }
    let parsed = url::Url::parse(&endpoint.url)?;
    let host = parsed
        .host_str()
        .map(|h| host_display(&parsed, h))
        .unwrap_or_default();
    if !["localhost", "127.0.0.1", "[::1]"].contains(&host.as_str()) {
        return Ok(0);
    }
    let port = parsed.port().map(|p| p.to_string()).unwrap_or_default();
    write_stderr(
        &([
            "  Over SSH? Forward the port, then open the link on your machine:".to_string(),
            format!("  ssh -L {port}:{host}:{port} <host>"),
            format!(
                "  If port {port} is busy locally, forward another port and use it in the link."
            ),
            String::new(),
            "  To connect from other devices, run `opencode-rs service set hostname 0.0.0.0`."
                .to_string(),
            String::new(),
        ]
        .join(EOL)
            + EOL),
    );
    Ok(0)
}

/// `remoteWarning`
pub fn remote_warning() -> String {
    [
        "This will expose your OpenCode server to the internet.",
        "Traffic is end-to-end encrypted, and access requires your server password.",
        "To pair locally instead, run `opencode-rs pair` without the --remote flag.",
    ]
    .join(EOL)
}

const REMOTE_NOT_ENABLED: &str =
    "Remote access was not enabled. To pair locally, run `opencode-rs pair`.";

/// The consent prompt's terminal (`RemoteConsentPrompt`).
pub trait ConsentPrompt {
    fn interactive(&self) -> bool;
    fn confirm(&self) -> Result<bool, crate::ui::Cancelled>;
}

struct TerminalPrompt;

impl ConsentPrompt for TerminalPrompt {
    fn interactive(&self) -> bool {
        crate::ui::interactive()
    }
    fn confirm(&self) -> Result<bool, crate::ui::Cancelled> {
        crate::ui::confirm("Expose your server to the internet?", true)
    }
}

#[derive(Debug, PartialEq)]
pub enum Consent {
    Accepted,
    /// Remote access stays off; exit with this code.
    Refused(i32),
}

/// `remoteConsent`: remote access is only explained and accepted the first time it is turned on; once accepted,
/// pairing goes straight through.
pub fn remote_consent(
    config: &ServiceConfig,
    info: &service::ServiceInfo,
    yes: bool,
    terminal: &dyn ConsentPrompt,
) -> anyhow::Result<Consent> {
    if info.remote.is_some() || info.remote_accepted == Some(true) {
        return Ok(Consent::Accepted);
    }
    if !yes && !terminal.interactive() {
        write_stderr(&format!(
            "{}{EOL}Run interactively or pass --yes to continue.{EOL}",
            remote_warning()
        ));
        return Ok(Consent::Refused(1));
    }
    crate::ui::log::warn(&remote_warning());
    if !yes {
        match terminal.confirm() {
            Err(crate::ui::Cancelled) => {
                crate::ui::cancel(REMOTE_NOT_ENABLED);
                return Ok(Consent::Refused(130));
            }
            Ok(false) => {
                crate::ui::log::info(REMOTE_NOT_ENABLED);
                return Ok(Consent::Refused(0));
            }
            Ok(true) => {}
        }
    }
    // `acceptRemote`
    let mut next = config.read();
    next.remote_accepted = Some(true);
    config.write(&next)?;
    Ok(Consent::Accepted)
}

/// The remote URL among the server's URLs: the one on `<route>.<tunnel hostname>`.
async fn find_remote_url(client: &Client, config: &ServiceConfig) -> Option<String> {
    let route = config.read().remote.map(|r| r.route)?;
    let hostname = crate::remote_tunnel::hostname(&route).ok().flatten()?;
    let info = client.call("server.info", Req::new()).await.ok()?;
    info.get("urls")?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .find_map(|candidate| {
            let parsed = url::Url::parse(candidate).ok()?;
            let host = parsed.host_str().map(|h| host_display(&parsed, h))?;
            (host == hostname.to_lowercase()).then(|| candidate.to_string())
        })
}

/// The service attaches the tunnel in the background, so wait for its URL to appear in server info.
async fn remote_url(client: &Client, config: &ServiceConfig) -> anyhow::Result<String> {
    let wait = async {
        loop {
            if let Some(url) = find_remote_url(client, config).await {
                return url;
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    };
    match tokio::time::timeout(std::time::Duration::from_secs(3 * 60), wait).await {
        Ok(url) => Ok(url),
        // The service may not inherit the shell's environment.
        Err(_) => anyhow::bail!(
            "Timed out waiting for the remote tunnel; run `opencode-rs pair --remote` again to retry.{EOL}Behind an HTTP proxy, give the background service its address with `opencode-rs service set env HTTPS_PROXY <url>` (and `NO_PROXY` for hosts to reach directly)."
        ),
    }
}

/// `ServiceConfig.set("remote", ...)`: turning remote access on creates the device's tunnel first (a tunnel that
/// cannot be created leaves remote access off instead of a service that keeps retrying), then restarts the service
/// with a route; turning it off forgets the route.
pub(super) async fn set_remote(config: &ServiceConfig, enabled: bool) -> anyhow::Result<()> {
    if enabled {
        crate::remote_tunnel::ensure().await?;
    }
    stop_service(config).await?;
    if enabled {
        config.remote()?;
        return Ok(());
    }
    let mut info = config.read();
    disable_remote(&mut info);
    config.write(&info)?;
    Ok(())
}

/// WHATWG `url.hostname` (IPv6 bracketed).
fn host_display(u: &url::Url, h: &str) -> String {
    match u.host() {
        Some(url::Host::Ipv6(_)) => {
            format!("[{}]", h.trim_start_matches('[').trim_end_matches(']'))
        }
        _ => h.to_string(),
    }
}
