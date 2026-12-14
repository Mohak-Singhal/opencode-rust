//! `opencode serve` (`handlers/serve.ts`, `server-process.ts`): foreground, `--stdio` (private
//! standalone child) and `--service` (background service election + registration) modes.

use std::time::{Duration, Instant};

use oc_server::service::{Registration, write_registration};
use oc_server::webui::WebUiSource;
use oc_util::Global;
use oc_util::version::{CHANNEL, VERSION};

use crate::service::{self, ServiceConfig};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mode {
    Default,
    Service,
    Stdio,
}

pub struct Options {
    pub mode: Mode,
    pub hostname: Option<String>,
    pub port: Option<i64>,
    pub cors: Option<Vec<String>>,
}

fn service_url(hostname: &str, port: u16) -> String {
    if hostname.contains(':') {
        format!("http://[{hostname}]:{port}")
    } else {
        format!("http://{hostname}:{port}")
    }
}

fn addr_in_use(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::AddrInUse)
    }) || e.to_string().contains("Address already in use")
}

fn server_options(
    hostname: &str,
    port: Option<u16>,
    cors: Vec<String>,
    password: &str,
    global: &Global,
    web_ui: &WebUiSource,
) -> oc_server::ServerOptions {
    oc_server::ServerOptions {
        hostname: hostname.to_string(),
        port,
        password: Some(password.to_string()),
        cors,
        version: VERSION.to_string(),
        tmp_dir: global.tmp.display().to_string(),
        cwd: None,
        web_ui: Some(web_ui.clone()),
        ready: false,
    }
}

/// Wait for a stop signal (`signals.rs`: SIGINT, SIGTERM, and SIGHUP with a terminal) and log which one ended
/// the server: a managed service is detached, so this line is the only trace of who stopped it. The teardown that
/// follows gets `ShutdownDeadline`'s 10 s; a second signal exits at once. `main` then exits 130 or 143.
/// `server.remoteAccessDenied`. Upstream dies when the policy cannot be read; here the tunnel stays off instead.
async fn remote_access_denied(server: &oc_server::RunningServer) -> Option<String> {
    server.remote_access_denied().await.unwrap_or_else(|error| {
        Some(format!(
            "The remote access policy could not be read ({error:?})"
        ))
    })
}

async fn wait_for_signal() {
    let name = crate::signals::stopped().await;
    tracing::info!(signal = name, "server stopping");
}

pub async fn run(global: &Global, opts: Options) -> anyhow::Result<i32> {
    // The inherited PTY handoff was captured and removed by main before the runtime started.
    let port = match opts.port {
        Some(p) if !(0..=65_535).contains(&p) => anyhow::bail!("Invalid port: {p}"),
        Some(p) => Some(p as u16),
        None => None,
    };
    // Every mode serves the web UI for non-API paths (`WebUi.handler()` in server-process.ts).
    let web_ui = crate::web_ui::load()?;
    match opts.mode {
        Mode::Service => run_service(global, opts.hostname, port, opts.cors, web_ui).await,
        Mode::Stdio | Mode::Default => {
            run_plain(global, opts.mode, opts.hostname, port, opts.cors, web_ui).await
        }
    }
}

async fn run_plain(
    global: &Global,
    mode: Mode,
    hostname: Option<String>,
    port: Option<u16>,
    cors: Option<Vec<String>>,
    web_ui: WebUiSource,
) -> anyhow::Result<i32> {
    let environment = crate::connection::env_password();
    let password = match &environment {
        Some(p) if !p.is_empty() => p.clone(),
        Some(_) => anyhow::bail!("Missing server password"),
        None => oc_server::service::generate_password(),
    };
    let hostname = hostname.unwrap_or_else(|| "127.0.0.1".into());
    let rt = crate::runtime::build(global)?;
    let (server, engine) = crate::runtime::serve(
        &rt,
        server_options(
            &hostname,
            port,
            cors.unwrap_or_default(),
            &password,
            global,
            &web_ui,
        ),
    )
    .await?;
    if let Err(error) = engine.ensure_machine_iroh().await {
        tracing::warn!(%error, "Machines connect over WebSockets only: Iroh is unavailable");
    }
    let url = server.url().to_string();
    if mode == Mode::Stdio {
        crate::term::write_stdout(&format!("{}\n", serde_json::json!({ "url": url })));
        // The owner holds our stdin; EOF ends the lease.
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = [0u8; 1024];
            let mut stdin = std::io::stdin();
            while let Ok(n) = stdin.read(&mut buf) {
                if n == 0 {
                    break;
                }
            }
            let _ = tx.send(());
        });
        tokio::select! {
            _ = rx => {}
            _ = wait_for_signal() => {}
        }
        server.shutdown().await;
        rt.runner.shell.shutdown().await;
        if let Some(c) = rt.app.coordinator.get() {
            c.shutdown().await;
        }
        rt.app.plugins.shutdown().await;
        rt.app.model_transport.shutdown().await;
        return Ok(0);
    }
    crate::term::write_stdout(&format!("server listening on {url}\n"));
    if environment.is_none() {
        crate::term::write_stdout(&format!("server password {password}\n"));
    }
    wait_for_signal().await;
    server.shutdown().await;
    rt.runner.shell.shutdown().await;
    if let Some(c) = rt.app.coordinator.get() {
        c.shutdown().await;
    }
    rt.app.plugins.shutdown().await;
    rt.app.model_transport.shutdown().await;
    Ok(0)
}

/// Waits until the fixed port can be bound. `Ok(true)` means a compatible service already owns it.
async fn wait_for_free_port(
    hostname: &str,
    port: u16,
    file: &std::path::Path,
    url: &str,
    deadline: Instant,
) -> anyhow::Result<bool> {
    let host = hostname
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    loop {
        match std::net::TcpListener::bind((host.as_str(), port)) {
            Ok(l) => {
                drop(l);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                if Instant::now() >= deadline {
                    anyhow::bail!(crate::port_owner::in_use_message(port, hostname));
                }
                let left = deadline.saturating_duration_since(Instant::now());
                if service::incumbent(file, url, left.min(service::PROBE_TIMEOUT))
                    .await
                    .is_some()
                {
                    return Ok(true);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(false)
}

/// Starts the server, retrying while the port is taken. `Ok(None)` means a compatible service took it.
#[allow(clippy::too_many_arguments)] // reason: mirrors the upstream call shape; a parameter struct would touch every caller
async fn serve_when_free(
    rt: &crate::runtime::Runtime,
    hostname: &str,
    port: u16,
    cors: &[String],
    password: &str,
    global: &Global,
    web_ui: &WebUiSource,
    file: &std::path::Path,
    url: &str,
    deadline: Instant,
) -> anyhow::Result<Option<oc_server::RunningServer>> {
    loop {
        match crate::runtime::serve(
            rt,
            server_options(
                hostname,
                Some(port),
                cors.to_vec(),
                password,
                global,
                web_ui,
            ),
        )
        .await
        {
            Ok((s, engine)) => {
                if let Err(error) = engine.ensure_machine_iroh().await {
                    tracing::warn!(%error, "Machines connect over WebSockets only: Iroh is unavailable");
                }
                // The managed service owns restart continuity.
                oc_backend::resume_suspended(&engine);
                oc_backend::prefetch_pty(&engine).await;
                return Ok(Some(s));
            }
            Err(e) if addr_in_use(&e) => {
                if Instant::now() >= deadline {
                    anyhow::bail!(crate::port_owner::in_use_message(port, hostname));
                }
                if service::incumbent(file, url, service::PROBE_TIMEOUT)
                    .await
                    .is_some()
                {
                    return Ok(None);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Writes the registration file, retrying like `fs.rename` upstream: a contender may poll it meanwhile.
fn write_registration_with_retry(
    file: &std::path::Path,
    registration: &Registration,
) -> anyhow::Result<()> {
    let mut attempt = 0;
    while let Err(e) = write_registration(file, registration) {
        if attempt >= 20 {
            return Err(e.into());
        }
        attempt += 1;
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    Ok(())
}

type Tunnel = (
    tokio::sync::watch::Sender<bool>,
    tokio::task::JoinHandle<()>,
);

/// Starts the remote access tunnel for `route` against the server's local address.
fn start_tunnel(server: &oc_server::RunningServer, route: String) -> Tunnel {
    let addr = server.local_addr();
    // A wildcard bind also listens on loopback, which is all the tunnel needs to reach.
    let target = if addr.ip().is_unspecified() {
        format!("127.0.0.1:{}", addr.port())
    } else {
        addr.to_string()
    };
    let meta = server.meta();
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(crate::remote_tunnel::run(
        route,
        target,
        move |url| meta.set_extra_urls(url.into_iter().collect()),
        stopped,
    ));
    (stop, task)
}

async fn run_service(
    global: &Global,
    hostname: Option<String>,
    port: Option<u16>,
    cors: Option<Vec<String>>,
    web_ui: WebUiSource,
) -> anyhow::Result<i32> {
    // A sandbox may deny $HOME; the service then keeps the cwd it was launched from (63c1a27af).
    if let Err(cause) = std::env::set_current_dir(&global.home) {
        tracing::warn!(cause = %cause, "failed to change service directory to home");
    }
    let config = ServiceConfig::new(global);
    let options = config.options(false);
    let info = config.read();
    let hostname = hostname
        .or(info.hostname.clone())
        .unwrap_or_else(|| "127.0.0.1".into());
    let port = port
        .or(info.port.map(|p| p as u16))
        .unwrap_or_else(|| service::default_port(CHANNEL));
    let url = service_url(&hostname, port);
    if service::incumbent(&options.file, &url, service::PROBE_TIMEOUT)
        .await
        .is_some()
    {
        return Ok(0);
    }
    let password = info
        .password
        .clone()
        .filter(|p| !p.is_empty())
        .unwrap_or_else(oc_server::service::generate_password);
    let cors = cors.or(info.cors.clone()).unwrap_or_default();

    // Election: whoever binds the fixed port owns the service.
    let deadline = Instant::now() + Duration::from_secs(15);
    if wait_for_free_port(&hostname, port, &options.file, &url, deadline).await? {
        return Ok(0);
    }
    let rt = crate::runtime::build(global)?;
    let Some(server) = serve_when_free(
        &rt,
        &hostname,
        port,
        &cors,
        &password,
        global,
        &web_ui,
        &options.file,
        &url,
        deadline,
    )
    .await?
    else {
        return Ok(0);
    };
    // onListen: persist the password, then register.
    if info.password.as_deref().is_none_or(str::is_empty) {
        config.password(Some(&password))?;
    }
    let bound = server.url().to_string();
    let registration = Registration::new(VERSION, &bound, &password);
    write_registration_with_retry(&options.file, &registration)?;
    // Remote access: the tunnel holds the service's route and its URL joins the server's URLs while attached. Managed
    // policy can turn remote access off (v2.4.6 #68919), and then the tunnel does not start.
    let remote = match (info.remote.clone(), remote_access_denied(&server).await) {
        (Some(_), Some(denied)) => {
            tracing::error!("{denied}; not starting the remote access tunnel");
            None
        }
        (remote, _) => remote,
    };
    let tunnel = remote.map(|remote| start_tunnel(&server, remote.route));
    crate::term::write_stdout(&format!("server listening on {bound}\n"));
    let file = options.file.clone();
    tokio::select! {
        _ = oc_server::service::watch_registration(file.clone(), registration.clone()) => {}
        _ = wait_for_signal() => {}
    }
    if let Some((stop, task)) = tunnel {
        let _ = stop.send(true);
        let _ = tokio::time::timeout(Duration::from_secs(3), task).await;
    }
    server.shutdown().await;
    rt.runner.shell.shutdown().await;
    if let Some(c) = rt.app.coordinator.get() {
        c.shutdown().await;
    }
    rt.app.plugins.shutdown().await;
    rt.app.model_transport.shutdown().await;
    oc_server::service::remove_registration_if_owned(&file, &registration);
    Ok(0)
}
