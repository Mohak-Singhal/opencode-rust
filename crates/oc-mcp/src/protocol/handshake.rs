//! Connection setup: the legacy `initialize` handshake, `2026-07-28` era negotiation via the
//! `server/discover` probe, and list-changed subscription setup.

use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::config::Protocol as ProtocolSetting;
use crate::error::{McpError, SdkErrorCode, codes};
use crate::jsonrpc;
use crate::transport::{SendOptions, TransportKind};

use super::{
    CLIENT_CAPABILITIES_META_KEY, CLIENT_INFO_META_KEY, Client, EVENTS_EXTENSION,
    LATEST_PROTOCOL_VERSION, MODERN_PROTOCOL_VERSION, PROTOCOL_VERSION_META_KEY, Pending,
    RequestOptions, SERVER_INFO_META_KEY, SUPPORTED_PROTOCOL_VERSIONS, is_modern,
};

impl Client {
    /// `Client.connect`: legacy handshake, or era negotiation for `auto` / a pinned revision.
    pub async fn connect(&self, timeout: Duration) -> Result<(), McpError> {
        match self.config.negotiation {
            None | Some(ProtocolSetting::Legacy) => {
                self.transport.start().await?;
                self.legacy_handshake(timeout).await
            }
            Some(setting) => {
                let result = self.negotiate(setting, timeout).await;
                match result {
                    Err(error) => {
                        self.transport.close().await;
                        Err(error)
                    }
                    Ok(None) => self.legacy_handshake(timeout).await,
                    Ok(Some((version, discover))) => {
                        self.apply_modern(version, discover, timeout).await;
                        Ok(())
                    }
                }
            }
        }
    }

    async fn legacy_handshake(&self, timeout: Duration) -> Result<(), McpError> {
        let result = async {
            let options = RequestOptions {
                timeout: Some(timeout),
                ..Default::default()
            };
            let result = self
                .request(
                    "initialize",
                    Some(json!({
                        "protocolVersion": LATEST_PROTOCOL_VERSION,
                        "capabilities": self.capabilities,
                        "clientInfo": self.config.client_info,
                    })),
                    &options,
                )
                .await?;
            let version = result
                .get("protocolVersion")
                .and_then(Value::as_str)
                .map(String::from);
            let Some(version) =
                version.filter(|v| SUPPORTED_PROTOCOL_VERSIONS.contains(&v.as_str()))
            else {
                return Err(McpError::other(format!(
                    "Server's protocol version is not supported: {}",
                    result
                        .get("protocolVersion")
                        .map(|v| v.as_str().map(String::from).unwrap_or(v.to_string()))
                        .unwrap_or("undefined".into())
                )));
            };
            *self.server_capabilities.write() = result.get("capabilities").cloned();
            *self.server_info.write() = result.get("serverInfo").cloned();
            self.transport.set_protocol_version(&version);
            *self.instructions.write() = result
                .get("instructions")
                .and_then(Value::as_str)
                .map(String::from);
            self.notify("notifications/initialized", None).await?;
            *self.negotiated.write() = Some(version);
            self.setup_list_changed();
            Ok(())
        }
        .await;
        if result.is_err() {
            self.transport.close().await;
        }
        result
    }

    fn setup_list_changed(&self) {
        let caps = self
            .server_capabilities
            .read()
            .clone()
            .unwrap_or(Value::Null);
        let flag = |key: &str| {
            caps.get(key)
                .and_then(|c| c.get("listChanged"))
                .and_then(Value::as_bool)
                == Some(true)
        };
        let event_list_changed = caps
            .get("extensions")
            .and_then(|extensions| extensions.get(EVENTS_EXTENSION))
            .and_then(|events| events.get("listChanged"))
            .and_then(Value::as_bool)
            == Some(true);
        *self.list_changed.write() = (
            flag("tools"),
            flag("prompts"),
            flag("resources"),
            event_list_changed,
        );
    }

    /// Era negotiation: `Ok(None)` = legacy, `Ok(Some(version, discover))` = modern.
    async fn negotiate(
        &self,
        setting: ProtocolSetting,
        timeout: Duration,
    ) -> Result<Option<(String, Value)>, McpError> {
        self.transport.start().await?;
        let pin = setting == ProtocolSetting::V2026_07_28;
        let fallback_available = !pin;
        let modern_versions = [MODERN_PROTOCOL_VERSION.to_string()];
        let mut requested = modern_versions[0].clone();
        let mut corrective_used = false;
        let mut probe_counter = 0;
        loop {
            probe_counter += 1;
            let id = format!("server-discover-probe-{probe_counter}");
            let probe = json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "server/discover",
                "params": {"_meta": {
                    PROTOCOL_VERSION_META_KEY: requested,
                    CLIENT_INFO_META_KEY: self.config.client_info,
                    CLIENT_CAPABILITIES_META_KEY: self.capabilities,
                }}
            });
            let key = jsonrpc::id_key(&json!(id));
            let (tx, rx) = oneshot::channel();
            self.pending
                .lock()
                .insert(key.clone(), Pending::Response(tx));
            let transport = self.transport.clone();
            let (err_tx, err_rx) = oneshot::channel::<McpError>();
            tokio::spawn(async move {
                if let Err(error) = transport.send(probe, SendOptions::default()).await {
                    let _ = err_tx.send(error);
                }
            });
            enum Outcome {
                Result(Value),
                Rpc(i64, String, Option<Value>),
                Http(u16, Option<String>, String),
                Auth(McpError),
                Network(McpError),
                Closed,
                Timeout,
            }
            let outcome = tokio::select! {
                response = rx => match response {
                    Ok(response) => match response.get("error") {
                        Some(error) => Outcome::Rpc(
                            error.get("code").and_then(Value::as_i64).unwrap_or(0),
                            error.get("message").and_then(Value::as_str).unwrap_or("").to_string(),
                            error.get("data").cloned(),
                        ),
                        None => Outcome::Result(response.get("result").cloned().unwrap_or(Value::Null)),
                    },
                    Err(_) => Outcome::Closed,
                },
                Ok(error) = err_rx => match error {
                    // Errors from the auth seam escape the probe as they are (`markAuthSeamEscape`).
                    McpError::Unauthorized(_) | McpError::InsufficientScope(_) | McpError::OAuth { .. } => {
                        Outcome::Auth(error)
                    }
                    McpError::Http { status, text, status_text, .. } => Outcome::Http(status, text, status_text),
                    other => Outcome::Network(other),
                },
                _ = tokio::time::sleep(timeout) => Outcome::Timeout,
            };
            self.pending.lock().remove(&key);
            // Upstream's stdio transport exposes `pid` and `stderr`, so the SDK classifies it as stdio: an unanswered
            // or closed probe there means a legacy server.
            let stdio = self.transport.kind() == TransportKind::Stdio;
            let closed = matches!(outcome, Outcome::Closed);
            let verdict: Result<Verdict, McpError> = match outcome {
                Outcome::Closed | Outcome::Timeout if stdio => Ok(Verdict::Legacy),
                Outcome::Result(result) => Ok(classify_result(
                    &result,
                    &modern_versions,
                    &requested,
                    fallback_available,
                )?),
                Outcome::Rpc(code, message, data) => classify_rpc(
                    code,
                    message,
                    data,
                    &modern_versions,
                    &requested,
                    fallback_available,
                ),
                Outcome::Http(status, body, status_text) => {
                    if status == 401 || status == 403 {
                        let denial = status == 403;
                        Err(McpError::Http {
                            code: if denial {
                                SdkErrorCode::ClientHttpForbidden
                            } else {
                                SdkErrorCode::ClientHttpAuthentication
                            },
                            message: format!(
                                "Version negotiation failed: {}",
                                if denial {
                                    "the server denied access (HTTP 403)"
                                } else {
                                    "the server requires authorization (HTTP 401)"
                                }
                            ),
                            status,
                            status_text,
                            text: body,
                        })
                    } else if status >= 500 {
                        Err(McpError::Http {
                            code: SdkErrorCode::EraNegotiationFailed,
                            message: format!(
                                "Version negotiation failed: the server answered the probe with HTTP {status}"
                            ),
                            status,
                            status_text,
                            text: body,
                        })
                    } else {
                        match body
                            .as_deref()
                            .and_then(|b| serde_json::from_str::<Value>(b).ok())
                            .and_then(|v| v.get("error").cloned())
                        {
                            Some(error) if error.get("code").is_some_and(Value::is_number) => {
                                classify_rpc(
                                    error["code"].as_i64().unwrap_or(0),
                                    error
                                        .get("message")
                                        .and_then(Value::as_str)
                                        .unwrap_or("")
                                        .to_string(),
                                    error.get("data").cloned(),
                                    &modern_versions,
                                    &requested,
                                    fallback_available,
                                )
                            }
                            _ => Ok(Verdict::Legacy),
                        }
                    }
                }
                Outcome::Auth(error) => Err(error),
                Outcome::Network(error) => Err(McpError::sdk_caused(
                    SdkErrorCode::EraNegotiationFailed,
                    format!("Version negotiation probe failed: {error}"),
                    error,
                )),
                Outcome::Closed => Err(McpError::sdk(
                    SdkErrorCode::EraNegotiationFailed,
                    "Version negotiation probe failed: Connection closed during the version negotiation probe",
                )),
                Outcome::Timeout => Err(McpError::sdk(
                    SdkErrorCode::RequestTimeout,
                    format!(
                        "Version negotiation probe timed out after {}ms",
                        timeout.as_millis()
                    ),
                )),
            };
            match verdict? {
                Verdict::Modern(version, discover) => return Ok(Some((version, discover))),
                Verdict::Corrective(version, error) => {
                    if corrective_used {
                        return Err(error);
                    }
                    corrective_used = true;
                    requested = version;
                }
                Verdict::Legacy => {
                    if pin {
                        return Err(McpError::sdk(
                            SdkErrorCode::EraNegotiationFailed,
                            if closed {
                                format!(
                                    "Version negotiation failed: the connection closed during the server/discover probe before the server offered pinned protocol version {MODERN_PROTOCOL_VERSION} (no fallback in pin mode)"
                                )
                            } else {
                                format!(
                                    "Version negotiation failed: the server did not offer pinned protocol version {MODERN_PROTOCOL_VERSION} via server/discover (no fallback in pin mode)"
                                )
                            },
                        ));
                    }
                    if closed {
                        // The transport died (e.g. the server process exited):
                        // upstream surfaces the SDK's bare ConnectionClosed here,
                        // and the connection layer's `explain` appends the
                        // transport's own exit error as the reason.
                        return Err(McpError::sdk(
                            SdkErrorCode::ConnectionClosed,
                            "Connection closed",
                        ));
                    }
                    return Ok(None);
                }
            }
        }
    }

    async fn apply_modern(&self, version: String, discover: Value, timeout: Duration) {
        *self.server_capabilities.write() = discover.get("capabilities").cloned();
        *self.server_info.write() = discover
            .get("_meta")
            .and_then(|m| m.get(SERVER_INFO_META_KEY))
            .cloned();
        *self.instructions.write() = discover
            .get("instructions")
            .and_then(Value::as_str)
            .map(String::from);
        *self.negotiated.write() = Some(version.clone());
        self.transport.set_protocol_version(&version);
        self.setup_list_changed();
        let (tools, prompts, resources, events) = *self.list_changed.read();
        let mut filter = Map::new();
        if tools {
            filter.insert("toolsListChanged".into(), json!(true));
        }
        if prompts {
            filter.insert("promptsListChanged".into(), json!(true));
        }
        if resources {
            filter.insert("resourcesListChanged".into(), json!(true));
        }
        if events {
            filter.insert("eventsListChanged".into(), json!(true));
        }
        if filter.is_empty() {
            return;
        }
        let listen_id = "listen:0".to_string();
        let (ack_tx, ack_rx) = oneshot::channel();
        *self.listen.lock() = Some((listen_id.clone(), Some(ack_tx)));
        let request = json!({
            "jsonrpc": "2.0",
            "id": listen_id,
            "method": "subscriptions/listen",
            "params": {"_meta": self.envelope().unwrap_or(json!({})), "notifications": filter}
        });
        let transport = self.transport.clone();
        let send_options = SendOptions {
            request_cancel: Some(CancellationToken::new()),
            ..Default::default()
        };
        let (err_tx, err_rx) = oneshot::channel::<McpError>();
        tokio::spawn(async move {
            if let Err(error) = transport.send(request, send_options).await {
                let _ = err_tx.send(error);
            }
        });
        let outcome = tokio::select! {
            _ = ack_rx => None,
            Ok(error) = err_rx => Some(error),
            _ = tokio::time::sleep(timeout) => Some(McpError::sdk(SdkErrorCode::RequestTimeout, "subscriptions/listen ack timed out")),
        };
        if let Some(error) = outcome {
            self.on_error(&error);
        }
    }
}

pub(super) enum Verdict {
    Modern(String, Value),
    Corrective(String, McpError),
    Legacy,
}

pub(super) fn classify_result(
    result: &Value,
    modern: &[String],
    requested: &str,
    fallback: bool,
) -> Result<Verdict, McpError> {
    let supported = result.get("supportedVersions").and_then(Value::as_array);
    let valid = supported.is_some_and(|s| s.iter().all(Value::is_string))
        && result.get("capabilities").is_some_and(Value::is_object)
        && result.get("instructions").is_none_or(Value::is_string);
    if !valid {
        return Ok(Verdict::Legacy);
    }
    let supported: Vec<String> = supported
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str().map(String::from))
        .collect();
    if let Some(version) = modern.iter().find(|v| supported.contains(v)) {
        let mut discover = result.clone();
        if let Some(obj) = discover.as_object_mut() {
            obj.remove("resultType");
        }
        return Ok(Verdict::Modern(version.clone(), discover));
    }
    if fallback {
        return Ok(Verdict::Legacy);
    }
    Err(McpError::UnsupportedProtocolVersion {
        message: format!("Unsupported protocol version: {requested}"),
        supported,
        requested: requested.to_string(),
    })
}

pub(super) fn classify_rpc(
    code: i64,
    message: String,
    data: Option<Value>,
    modern: &[String],
    requested: &str,
    fallback: bool,
) -> Result<Verdict, McpError> {
    if code != codes::UNSUPPORTED_PROTOCOL_VERSION {
        return Ok(Verdict::Legacy);
    }
    let supported: Option<Vec<String>> = data
        .as_ref()
        .and_then(|d| d.get("supported"))
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty() && a.iter().all(Value::is_string))
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        });
    let Some(supported) = supported else {
        return Ok(Verdict::Legacy);
    };
    let req = data
        .as_ref()
        .and_then(|d| d.get("requested"))
        .and_then(Value::as_str)
        .unwrap_or(requested)
        .to_string();
    let error = McpError::UnsupportedProtocolVersion {
        message,
        supported: supported.clone(),
        requested: req,
    };
    let supported_modern: Vec<&String> = supported.iter().filter(|v| is_modern(v)).collect();
    if let Some(mutual) = modern.iter().find(|v| supported_modern.contains(v)) {
        return Ok(Verdict::Corrective(mutual.clone(), error));
    }
    if !supported_modern.is_empty() {
        return Err(error);
    }
    if fallback {
        Ok(Verdict::Legacy)
    } else {
        Err(error)
    }
}
