//! Opening and attaching a `Connection`.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use parking_lot::Mutex;
use tokio::sync::mpsc;
use url::Url;

use crate::config::{ServerConfig, TimeoutConfig};
use crate::error::McpError;
use crate::oauth::ConnectAuth;
use crate::oauth::fetch::Fetcher;
use crate::protocol::ElicitationHandler;
use crate::transport::Transport;
use crate::transport::http::{HttpOptions, HttpTransport};
use crate::transport::stdio::{StdioOptions, StdioTransport};
use crate::types::ClientInfo;

use super::{
    ATTACHED_EXECUTION_TIMEOUT, ConnectError, ConnectOptions, Connection, Handshake, Opened,
    SessionState, connect_error, handshake, initialize, rejects_unknown_query, resolve_cwd,
    retrying,
};

impl Connection {
    /// Connects a server that answers `roots/list` and does not declare MCP Events. `auth_provider` is used for
    /// remote servers only.
    pub async fn connect(
        server: &str,
        config: &ServerConfig,
        directory: &Path,
        auth_provider: Option<Arc<ConnectAuth>>,
        elicitation: Option<Arc<dyn ElicitationHandler>>,
        client_info: &ClientInfo,
    ) -> Result<Connection, ConnectError> {
        Self::open(ConnectOptions {
            server,
            config,
            directory,
            auth_provider,
            elicitation,
            client_info,
            roots: true,
            events: false,
            skills: false,
        })
        .await
    }

    /// `McpClient.connect`.
    pub async fn open(options: ConnectOptions<'_>) -> Result<Connection, ConnectError> {
        let (server, config, directory) = (options.server, options.config, options.directory);
        let last_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let session = Arc::new(Mutex::new(SessionState::default()));
        let opened: Result<Opened, McpError> = match config {
            ServerConfig::Local(local) => {
                let mut parts = local.command.iter();
                let command = parts.next().cloned().unwrap_or_default();
                let args: Vec<String> = parts.cloned().collect();
                let mut environment = IndexMap::new();
                if command == "opencode" {
                    environment.insert("BUN_BE_BUN".to_string(), "1".to_string());
                }
                for (k, v) in local.environment.iter().flatten() {
                    environment.insert(k.clone(), v.clone());
                }
                let cwd = resolve_cwd(directory, local.cwd.as_deref());
                let (tx, rx) = mpsc::unbounded_channel();
                let transport: Arc<dyn Transport> = StdioTransport::new(
                    StdioOptions {
                        server: server.to_string(),
                        command,
                        args,
                        cwd,
                        environment,
                    },
                    tx,
                );
                initialize(&options, transport, rx, last_error.clone()).await
            }
            ServerConfig::Remote(remote) => {
                let Ok(configured) = Url::parse(&remote.url) else {
                    return Err(ConnectError::connect(
                        server,
                        format!("Invalid MCP server URL: {}", remote.url),
                    ));
                };
                let fetch = Fetcher::new(server.to_string());
                // Servers that bundle their own Code Mode expose raw tools with ?codemode=false.
                let mut url = configured.clone();
                let added_codemode = remote.codemode != Some(false)
                    && !url.query_pairs().any(|(k, _)| k == "codemode")
                    && !rejects_unknown_query(&url);
                if added_codemode {
                    let mut pairs: Vec<(String, String)> = url
                        .query_pairs()
                        .map(|(k, v)| (k.into_owned(), v.into_owned()))
                        .collect();
                    pairs.push(("codemode".into(), "false".into()));
                    url.set_query(Some(&crate::oauth::fetch::encode_form(&pairs)));
                }
                let deadline = Instant::now() + Duration::from_millis(config.startup_timeout_ms());
                let open = |url: Url| {
                    let fetch = fetch.clone();
                    let auth_provider = options.auth_provider.clone();
                    let last_error = last_error.clone();
                    let options = &options;
                    async move {
                        let (tx, rx) = mpsc::unbounded_channel();
                        let transport: Arc<dyn Transport> = HttpTransport::new(
                            HttpOptions {
                                url,
                                headers: remote.headers.clone(),
                                auth_provider,
                                fetch,
                            },
                            tx,
                        );
                        initialize(options, transport, rx, last_error).await
                    }
                };
                retrying(server, "MCP connect", Some(deadline), || {
                    let open = &open;
                    let url = url.clone();
                    let configured = configured.clone();
                    async move {
                        match open(url).await {
                            Err(error)
                                if added_codemode
                                    && matches!(error.http_status(), Some(400) | Some(404)) =>
                            {
                                // Servers that reject unknown query params get one retry at the configured URL.
                                open(configured).await
                            }
                            other => other,
                        }
                    }
                })
                .await
            }
        };
        let opened = opened.map_err(|error| connect_error(server, &error, &last_error))?;
        Ok(Connection {
            server: server.to_string(),
            client: opened.client,
            last_error,
            session,
            catalog: Duration::from_millis(TimeoutConfig::catalog_ms(config.timeout())),
            execution: Duration::from_millis(TimeoutConfig::execution_ms(config.timeout())),
            closed: Mutex::new(false),
            event_types: tokio::sync::Mutex::new(None),
        })
    }

    /// `McpClient.connect` with an `attached` config: an MCP server a client hosts over a transport the client already
    /// opened, such as a socket (`mcp/socket-client.ts`). Attached clients run ordinary SDK servers over the legacy
    /// `initialize` handshake, with the default startup and catalog timeouts and a 10-minute execution timeout. The
    /// connection answers `roots/list` and does not declare MCP Events.
    pub async fn attach(
        server: &str,
        transport: Arc<dyn Transport>,
        events: mpsc::UnboundedReceiver<crate::transport::TransportEvent>,
        directory: &Path,
        elicitation: Option<Arc<dyn ElicitationHandler>>,
        client_info: &ClientInfo,
    ) -> Result<Connection, ConnectError> {
        let last_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let opened = handshake(
            Handshake {
                server,
                directory,
                elicitation,
                client_info,
                roots: true,
                events: false,
                skills: false,
                negotiation: Some(crate::config::Protocol::Legacy),
                startup: Duration::from_millis(TimeoutConfig::startup_ms(None)),
            },
            transport,
            events,
            last_error.clone(),
        )
        .await
        .map_err(|error| connect_error(server, &error, &last_error))?;
        Ok(Connection {
            server: server.to_string(),
            client: opened.client,
            last_error,
            session: Arc::new(Mutex::new(SessionState::default())),
            catalog: Duration::from_millis(TimeoutConfig::catalog_ms(None)),
            execution: ATTACHED_EXECUTION_TIMEOUT,
            closed: Mutex::new(false),
            event_types: tokio::sync::Mutex::new(None),
        })
    }
}
